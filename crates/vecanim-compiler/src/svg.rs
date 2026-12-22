//! Colour substitution in generated SVG markup.

use std::borrow::Cow;
use std::collections::HashSet;

use vecanim_ir::Rgb;
use crate::css::{
    CssNamespaces, CssSheetItem, CssShorthandToken, decode_css_ident, for_each_parsed_decl,
    is_unconditional_media_prelude, keyframes_rule_name, parse_css_decls, parse_namespace_rule,
    parse_stylesheet_items, selector_has_unsafe_attr_context_ns,
    selector_has_unsupported_syntax_ns, selector_is_positional_ns, selector_mentions_attr_ns,
    selector_specificity_if_matches_hover_ns, selector_specificity_if_matches_ns,
    selector_specificity_if_matches_without_path_length_ns, split_css_selector_list,
    split_important, strip_css_comments_preserve_quotes, strip_important_from_style_text_for,
    style_text_declares_any_prop, stylesheet_mentions_attr, tokenize_css_shorthand,
    trim_css_comments_and_ws,
};

const CURRENT_COLOR: &[u8] = b"currentcolor";

fn is_css_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

fn is_color_capable_css_prop(name: &str) -> bool {
    let decoded;
    let trimmed = if name.contains('\\') {
        decoded = decode_css_ident(name);
        decoded.trim()
    } else {
        name.trim()
    };
    if trimmed.starts_with("--") {
        return true;
    }
    trimmed.eq_ignore_ascii_case("fill")
        || trimmed.eq_ignore_ascii_case("stroke")
        || trimmed.eq_ignore_ascii_case("color")
        || trimmed.eq_ignore_ascii_case("stop-color")
        || trimmed.eq_ignore_ascii_case("flood-color")
        || trimmed.eq_ignore_ascii_case("lighting-color")
        || trimmed.eq_ignore_ascii_case("solid-color")
        || trimmed.eq_ignore_ascii_case("background")
        || trimmed.eq_ignore_ascii_case("background-color")
        || trimmed.eq_ignore_ascii_case("border")
        || trimmed.eq_ignore_ascii_case("border-color")
        || trimmed.eq_ignore_ascii_case("border-top")
        || trimmed.eq_ignore_ascii_case("border-right")
        || trimmed.eq_ignore_ascii_case("border-bottom")
        || trimmed.eq_ignore_ascii_case("border-left")
        || trimmed.eq_ignore_ascii_case("border-top-color")
        || trimmed.eq_ignore_ascii_case("border-right-color")
        || trimmed.eq_ignore_ascii_case("border-bottom-color")
        || trimmed.eq_ignore_ascii_case("border-left-color")
        || trimmed.eq_ignore_ascii_case("border-inline")
        || trimmed.eq_ignore_ascii_case("border-inline-color")
        || trimmed.eq_ignore_ascii_case("border-inline-start")
        || trimmed.eq_ignore_ascii_case("border-inline-start-color")
        || trimmed.eq_ignore_ascii_case("border-inline-end")
        || trimmed.eq_ignore_ascii_case("border-inline-end-color")
        || trimmed.eq_ignore_ascii_case("border-block")
        || trimmed.eq_ignore_ascii_case("border-block-color")
        || trimmed.eq_ignore_ascii_case("border-block-start")
        || trimmed.eq_ignore_ascii_case("border-block-start-color")
        || trimmed.eq_ignore_ascii_case("border-block-end")
        || trimmed.eq_ignore_ascii_case("border-block-end-color")
        || trimmed.eq_ignore_ascii_case("outline")
        || trimmed.eq_ignore_ascii_case("outline-color")
        || trimmed.eq_ignore_ascii_case("text-decoration")
        || trimmed.eq_ignore_ascii_case("text-decoration-color")
        || trimmed.eq_ignore_ascii_case("text-emphasis")
        || trimmed.eq_ignore_ascii_case("text-emphasis-color")
        || trimmed.eq_ignore_ascii_case("caret-color")
        || trimmed.eq_ignore_ascii_case("accent-color")
        || trimmed.eq_ignore_ascii_case("column-rule")
        || trimmed.eq_ignore_ascii_case("column-rule-color")
        || trimmed.eq_ignore_ascii_case("box-shadow")
        || trimmed.eq_ignore_ascii_case("text-shadow")
        || trimmed.eq_ignore_ascii_case("filter")
        || trimmed.eq_ignore_ascii_case("-webkit-filter")
        || trimmed.eq_ignore_ascii_case("scrollbar-color")
}

fn is_smil_value_attr(name: &str) -> bool {
    name.eq_ignore_ascii_case("values")
        || name.eq_ignore_ascii_case("from")
        || name.eq_ignore_ascii_case("to")
        || name.eq_ignore_ascii_case("by")
}

fn is_color_capable_attr(name: &str) -> bool {
    name.eq_ignore_ascii_case("fill")
        || name.eq_ignore_ascii_case("stroke")
        || name.eq_ignore_ascii_case("color")
        || name.eq_ignore_ascii_case("stop-color")
        || name.eq_ignore_ascii_case("flood-color")
        || name.eq_ignore_ascii_case("lighting-color")
        || name.eq_ignore_ascii_case("solid-color")
        || name.eq_ignore_ascii_case("filter")
        || name.eq_ignore_ascii_case("style")
        || is_smil_value_attr(name)
}

fn is_css_var_capable_attr(name: &str) -> bool {
    is_color_capable_attr(name)
        || name.eq_ignore_ascii_case("opacity")
        || name.eq_ignore_ascii_case("fill-opacity")
        || name.eq_ignore_ascii_case("fill-rule")
        || name.eq_ignore_ascii_case("clip-rule")
        || name.eq_ignore_ascii_case("stroke-opacity")
        || name.eq_ignore_ascii_case("stop-opacity")
        || name.eq_ignore_ascii_case("flood-opacity")
        || name.eq_ignore_ascii_case("solid-opacity")
        || name.eq_ignore_ascii_case("stroke-width")
        || name.eq_ignore_ascii_case("stroke-dasharray")
        || name.eq_ignore_ascii_case("stroke-dashoffset")
        || name.eq_ignore_ascii_case("stroke-linecap")
        || name.eq_ignore_ascii_case("stroke-linejoin")
        || name.eq_ignore_ascii_case("stroke-miterlimit")
        || name.eq_ignore_ascii_case("display")
        || name.eq_ignore_ascii_case("visibility")
        || name.eq_ignore_ascii_case("paint-order")
        || name.eq_ignore_ascii_case("vector-effect")
        || name.eq_ignore_ascii_case("shape-rendering")
        || name.eq_ignore_ascii_case("image-rendering")
        || name.eq_ignore_ascii_case("text-rendering")
        || name.eq_ignore_ascii_case("color-interpolation")
        || name.eq_ignore_ascii_case("color-interpolation-filters")
        || name.eq_ignore_ascii_case("color-rendering")
        || name.eq_ignore_ascii_case("filter")
        || name.eq_ignore_ascii_case("clip-path")
        || name.eq_ignore_ascii_case("mask")
        || name.eq_ignore_ascii_case("marker")
        || name.eq_ignore_ascii_case("marker-start")
        || name.eq_ignore_ascii_case("marker-mid")
        || name.eq_ignore_ascii_case("marker-end")
        || name.eq_ignore_ascii_case("mix-blend-mode")
        || name.eq_ignore_ascii_case("isolation")
        || name.eq_ignore_ascii_case("overflow")
        || name.eq_ignore_ascii_case("pointer-events")
        || name.eq_ignore_ascii_case("cursor")
        || name.eq_ignore_ascii_case("font")
        || name.eq_ignore_ascii_case("font-family")
        || name.eq_ignore_ascii_case("font-size")
        || name.eq_ignore_ascii_case("font-size-adjust")
        || name.eq_ignore_ascii_case("font-stretch")
        || name.eq_ignore_ascii_case("font-style")
        || name.eq_ignore_ascii_case("font-variant")
        || name.eq_ignore_ascii_case("font-weight")
        || name.eq_ignore_ascii_case("letter-spacing")
        || name.eq_ignore_ascii_case("word-spacing")
        || name.eq_ignore_ascii_case("text-anchor")
        || name.eq_ignore_ascii_case("text-decoration")
        || name.eq_ignore_ascii_case("direction")
        || name.eq_ignore_ascii_case("unicode-bidi")
        || name.eq_ignore_ascii_case("writing-mode")
        || name.eq_ignore_ascii_case("dominant-baseline")
        || name.eq_ignore_ascii_case("alignment-baseline")
        || name.eq_ignore_ascii_case("baseline-shift")
        || name.eq_ignore_ascii_case("transform")
        || name.eq_ignore_ascii_case("transform-origin")
        || name.eq_ignore_ascii_case("transform-box")
        || name.eq_ignore_ascii_case("d")
        || name.eq_ignore_ascii_case("cx")
        || name.eq_ignore_ascii_case("cy")
        || name.eq_ignore_ascii_case("r")
        || name.eq_ignore_ascii_case("rx")
        || name.eq_ignore_ascii_case("ry")
        || name.eq_ignore_ascii_case("x")
        || name.eq_ignore_ascii_case("y")
        || name.eq_ignore_ascii_case("width")
        || name.eq_ignore_ascii_case("height")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssColorScanMode {
    /// Standalone XML color attribute (`fill`, `stroke`, `values`, etc.).
    AttrValue,
    /// Inline `style="..."` declaration list (`prop: val; ...`).
    InlineStyle,
    /// Full `<style>` stylesheet (`selector { prop: val; ... }`).
    Stylesheet,
}

struct CssColorScanState {
    mode: CssColorScanMode,
    brace_depth: usize,
    in_value: bool,
    in_comment: bool,
    in_quote: Option<u8>,
    escape_next: bool,
    url_paren: usize,
    prop_buf: String,
    prop_is_color: bool,
    prev_was_escaped: bool,
}

impl CssColorScanState {
    fn new(mode: CssColorScanMode) -> Self {
        Self {
            mode,
            brace_depth: 0,
            in_value: mode == CssColorScanMode::AttrValue,
            in_comment: false,
            in_quote: None,
            escape_next: false,
            url_paren: 0,
            prop_buf: String::new(),
            prop_is_color: mode == CssColorScanMode::AttrValue,
            prev_was_escaped: false,
        }
    }

    fn scan_chunk(&mut self, src: &str, base: usize, cb: &mut impl FnMut(usize, usize)) {
        let bytes = src.as_bytes();
        let skip_quotes = self.mode != CssColorScanMode::AttrValue;
        let mut i = 0usize;
        while i < bytes.len() {
            if self.in_comment {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    self.in_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(q) = self.in_quote {
                if self.escape_next {
                    self.escape_next = false;
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'\\' {
                    self.escape_next = true;
                    i += 1;
                    continue;
                }
                if bytes[i] == q {
                    self.in_quote = None;
                    i += 1;
                    continue;
                }
                let ch = src[i..].chars().next().unwrap();
                i += ch.len_utf8();
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                self.in_comment = true;
                i += 2;
                continue;
            }
            if self.url_paren > 0 {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    self.in_quote = Some(bytes[i]);
                    i += 1;
                    continue;
                }
                match bytes[i] {
                    b'(' => self.url_paren += 1,
                    b')' => self.url_paren -= 1,
                    _ => {}
                }
                i += 1;
                continue;
            }
            if skip_quotes && bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next_ch = src[i + 1..].chars().next().unwrap();
                let in_prop_name = match self.mode {
                    CssColorScanMode::Stylesheet => self.brace_depth > 0 && !self.in_value,
                    CssColorScanMode::InlineStyle => !self.in_value,
                    CssColorScanMode::AttrValue => false,
                };
                if in_prop_name && self.prop_buf.len() + 1 + next_ch.len_utf8() <= 128 {
                    self.prop_buf.push('\\');
                    self.prop_buf.push(next_ch);
                }
                self.prev_was_escaped = true;
                i += 1 + next_ch.len_utf8();
                continue;
            }
            let was_escaped = self.prev_was_escaped;
            self.prev_was_escaped = false;
            if skip_quotes && (bytes[i] == b'"' || bytes[i] == b'\'') {
                self.in_quote = Some(bytes[i]);
                i += 1;
                continue;
            }
            // Skip `url(...)` paint-server references and `var(...)` expressions
            // (undefined `var()` fallbacks are already unwrapped by `resolve_css_var_fallbacks`,
            // so any remaining `var(--defined, currentColor)` uses its defined custom property).
            if !was_escaped
                && i + 4 <= bytes.len()
                && (bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
                    || bytes[i..i + 4].eq_ignore_ascii_case(b"var("))
                && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
            {
                self.url_paren = 1;
                i += 4;
                continue;
            }
            match self.mode {
                CssColorScanMode::Stylesheet => match bytes[i] {
                    b'{' => {
                        self.brace_depth += 1;
                        self.in_value = false;
                        self.prop_is_color = false;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    b'}' => {
                        self.brace_depth = self.brace_depth.saturating_sub(1);
                        self.in_value = false;
                        self.prop_is_color = false;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    b':' if self.brace_depth > 0 && !self.in_value => {
                        self.prop_is_color = is_color_capable_css_prop(&self.prop_buf);
                        self.in_value = true;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    b';' => {
                        self.in_value = false;
                        self.prop_is_color = false;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    _ if self.brace_depth > 0 && !self.in_value => {
                        let ch = src[i..].chars().next().unwrap();
                        if !(self.prop_buf.is_empty() && ch.is_ascii_whitespace())
                            && self.prop_buf.len() < 128
                        {
                            self.prop_buf.push(ch);
                        }
                        i += ch.len_utf8();
                        continue;
                    }
                    _ => {}
                },
                CssColorScanMode::InlineStyle => match bytes[i] {
                    b':' if !self.in_value => {
                        self.prop_is_color = is_color_capable_css_prop(&self.prop_buf);
                        self.in_value = true;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    b';' => {
                        self.in_value = false;
                        self.prop_is_color = false;
                        self.prop_buf.clear();
                        i += 1;
                        continue;
                    }
                    _ if !self.in_value => {
                        let ch = src[i..].chars().next().unwrap();
                        if !(self.prop_buf.is_empty() && ch.is_ascii_whitespace())
                            && self.prop_buf.len() < 128
                        {
                            self.prop_buf.push(ch);
                        }
                        i += ch.len_utf8();
                        continue;
                    }
                    _ => {}
                },
                CssColorScanMode::AttrValue => {}
            }
            let allow_match = match self.mode {
                CssColorScanMode::AttrValue => true,
                CssColorScanMode::InlineStyle => self.in_value && self.prop_is_color,
                CssColorScanMode::Stylesheet => {
                    self.brace_depth > 0 && self.in_value && self.prop_is_color
                }
            };
            if allow_match
                && i + CURRENT_COLOR.len() <= bytes.len()
                && bytes[i..i + CURRENT_COLOR.len()].eq_ignore_ascii_case(CURRENT_COLOR)
            {
                let before_ok = !was_escaped
                    && (i == 0
                        || (!is_css_ident_byte(bytes[i - 1])
                            && bytes[i - 1] != b'#'
                            && bytes[i - 1] != b'.'));
                let after_ok = i + CURRENT_COLOR.len() == bytes.len()
                    || !is_css_ident_byte(bytes[i + CURRENT_COLOR.len()]);
                if before_ok && after_ok {
                    cb(base + i, base + i + CURRENT_COLOR.len());
                    i += CURRENT_COLOR.len();
                    continue;
                }
            }
            i += 1;
        }
    }
}

fn scan_css_current_color(
    src: &str,
    base: usize,
    mode: CssColorScanMode,
    cb: &mut impl FnMut(usize, usize),
) {
    CssColorScanState::new(mode).scan_chunk(src, base, cb);
}

fn decode_xml_char_ref_at(raw: &str, amp_idx: usize) -> Option<(char, usize)> {
    let bytes = raw.as_bytes();
    if bytes.get(amp_idx) != Some(&b'&') {
        return None;
    }
    let rest = &raw[amp_idx + 1..];
    if let Some(num_rest) = rest.strip_prefix('#') {
        let (is_hex, digits_start_rel) =
            if num_rest.starts_with('x') || num_rest.starts_with('X') {
                (true, 1usize)
            } else {
                (false, 0usize)
            };
        let digits_slice = &num_rest[digits_start_rel..];
        let dbytes = digits_slice.as_bytes();
        let mut len = 0usize;
        while len < dbytes.len()
            && if is_hex {
                dbytes[len].is_ascii_hexdigit()
            } else {
                dbytes[len].is_ascii_digit()
            }
        {
            len += 1;
        }
        if len == 0 || dbytes.get(len) != Some(&b';') {
            return None;
        }
        let end_idx = amp_idx + 1 + 1 + digits_start_rel + len + 1;
        let trimmed = digits_slice[..len].trim_start_matches('0');
        let max_sig_digits = if is_hex { 6 } else { 7 };
        if trimmed.is_empty() || trimmed.len() > max_sig_digits {
            return None;
        }
        let code = u32::from_str_radix(trimmed, if is_hex { 16 } else { 10 }).ok()?;
        let is_xml_char = matches!(
            code,
            0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
        );
        return is_xml_char
            .then(|| char::from_u32(code))
            .flatten()
            .map(|ch| (ch, end_idx));
    }
    for (name, ch) in [
        ("amp;", '&'),
        ("lt;", '<'),
        ("gt;", '>'),
        ("quot;", '"'),
        ("apos;", '\''),
    ] {
        if rest.starts_with(name) {
            return Some((ch, amp_idx + 1 + name.len()));
        }
    }
    None
}

fn push_raw_with_map(
    raw: &str,
    base: usize,
    logical: &mut String,
    src_ranges: &mut Vec<(usize, usize)>,
) {
    logical.push_str(raw);
    for k in 0..raw.len() {
        src_ranges.push((base + k, base + k + 1));
    }
}

fn push_xml_decoded_with_map(
    raw: &str,
    base: usize,
    logical: &mut String,
    src_ranges: &mut Vec<(usize, usize)>,
) {
    let bytes = raw.as_bytes();
    if !bytes.contains(&b'&') {
        push_raw_with_map(raw, base, logical, src_ranges);
        return;
    }
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, end)) = decode_xml_char_ref_at(raw, i)
        {
            logical.push(ch);
            for _ in 0..ch.len_utf8() {
                src_ranges.push((base + i, base + end));
            }
            i = end;
            continue;
        }
        let step = raw[i..].chars().next().map_or(1, char::len_utf8);
        logical.push_str(&raw[i..i + step]);
        for k in i..i + step {
            src_ranges.push((base + k, base + k + 1));
        }
        i += step;
    }
}

fn flush_logical_current_color(
    logical: &str,
    src_ranges: &[(usize, usize)],
    mode: CssColorScanMode,
    cb: &mut impl FnMut(usize, usize, bool),
) {
    if logical.is_empty() {
        return;
    }
    scan_css_current_color(logical, 0, mode, &mut |l_start, l_end| {
        if l_start >= l_end || l_end > src_ranges.len() {
            return;
        }
        // Emit maximal contiguous runs in `src`: the first run receives the replacement color,
        // and any subsequent runs (when `currentColor` was split across `<![CDATA[` / XML comments)
        // are removed cleanly without breaking surrounding XML delimiters.
        let mut first = true;
        let (mut run_start, mut run_end) = src_ranges[l_start];
        for &(s, e) in &src_ranges[l_start + 1..l_end] {
            if s <= run_end {
                run_end = run_end.max(e);
            } else {
                cb(run_start, run_end, first);
                first = false;
                run_start = s;
                run_end = e;
            }
        }
        cb(run_start, run_end, first);
    });
}

fn decode_xml_attr_cow(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.as_bytes().contains(&b'&') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, end)) = decode_xml_char_ref_at(raw, i)
        {
            out.push(ch);
            i = end;
            continue;
        }
        let step = raw[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&raw[i..i + step]);
        i += step;
    }
    std::borrow::Cow::Owned(out)
}

const SVG_XMLNS_URI: &str = "http://www.w3.org/2000/svg";

struct SvgNsStack {
    frames: Vec<(String, Option<Option<String>>, Vec<(String, Option<String>)>)>,
    default_ns: Option<String>,
    prefixes: std::collections::HashMap<String, String>,
}

impl SvgNsStack {
    fn new() -> Self {
        Self {
            frames: Vec::new(),
            default_ns: None,
            prefixes: std::collections::HashMap::new(),
        }
    }

    fn push(&mut self, tag_name: &str, xmlns_attrs: &[(&str, &str)]) {
        let mut prev_default: Option<Option<String>> = None;
        let mut prev_prefixes: Vec<(String, Option<String>)> = Vec::new();
        for &(k, v) in xmlns_attrs {
            let decoded = decode_xml_attr_cow(v);
            let uri = decoded.trim();
            if k == "xmlns" {
                if prev_default.is_none() {
                    prev_default = Some(self.default_ns.clone());
                }
                self.default_ns = (!uri.is_empty()).then(|| uri.to_owned());
            } else if let Some(prefix) = k.strip_prefix("xmlns:")
                && !prefix.is_empty()
            {
                let old = self.prefixes.insert(prefix.to_owned(), uri.to_owned());
                prev_prefixes.push((prefix.to_owned(), old));
            }
        }
        self.frames
            .push((tag_name.to_owned(), prev_default, prev_prefixes));
    }

    fn pop(&mut self, tag_name: &str) {
        let Some(pos) = self.frames.iter().rposition(|(n, _, _)| n == tag_name) else {
            return;
        };
        while self.frames.len() > pos {
            if let Some((_, prev_default, prev_prefixes)) = self.frames.pop() {
                if let Some(old_def) = prev_default {
                    self.default_ns = old_def;
                }
                for (prefix, old_uri) in prev_prefixes.into_iter().rev() {
                    match old_uri {
                        Some(u) => {
                            self.prefixes.insert(prefix, u);
                        }
                        None => {
                            self.prefixes.remove(&prefix);
                        }
                    }
                }
            }
        }
    }

    fn svg_local_name<'a>(&self, tag_name: &'a str) -> Option<&'a str> {
        if let Some((prefix, local)) = tag_name.split_once(':') {
            (self.prefixes.get(prefix).map(String::as_str) == Some(SVG_XMLNS_URI)).then_some(local)
        } else {
            let in_svg = self
                .default_ns
                .as_deref()
                .is_none_or(|uri| uri == SVG_XMLNS_URI);
            in_svg.then_some(tag_name)
        }
    }

    fn is_svg_style_tag(&self, tag_name: &str) -> bool {
        self.svg_local_name(tag_name)
            .is_some_and(|local| local.eq_ignore_ascii_case("style"))
    }

    fn is_svg_elem_with_attrs(&self, tag_name: &str, xmlns_attrs: &[(&str, &str)]) -> bool {
        if let Some((prefix, _)) = tag_name.split_once(':') {
            for &(k, v) in xmlns_attrs.iter().rev() {
                if let Some(p) = k.strip_prefix("xmlns:")
                    && p == prefix
                {
                    return decode_xml_attr_cow(v).trim() == SVG_XMLNS_URI;
                }
            }
            self.prefixes.get(prefix).map(String::as_str) == Some(SVG_XMLNS_URI)
        } else {
            for &(k, v) in xmlns_attrs.iter().rev() {
                if k == "xmlns" {
                    let uri = decode_xml_attr_cow(v);
                    let u = uri.trim();
                    return u.is_empty() || u == SVG_XMLNS_URI;
                }
            }
            self.default_ns
                .as_deref()
                .is_none_or(|uri| uri == SVG_XMLNS_URI)
        }
    }
}

fn collect_tag_xmlns_attrs(tag: &str, name_end: usize, body_end: usize) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let tbytes = tag.as_bytes();
    let mut a = name_end;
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
        if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
            out.push((attr_name, &tag[vs..ve]));
        }
        a = next_a;
    }
    out
}

fn scan_current_color_ranges(src: &str, mut cb: impl FnMut(usize, usize, bool)) {
    let bytes = src.as_bytes();
    let has_literal = bytes
        .windows(CURRENT_COLOR.len())
        .any(|w| w.eq_ignore_ascii_case(CURRENT_COLOR));
    let has_style_tag = bytes.windows(5).any(|w| w.eq_ignore_ascii_case(b"style"));
    let has_entity = bytes.contains(&b'&');
    if !has_literal && !has_style_tag && !has_entity {
        return;
    }
    let mut i = 0usize;
    let mut style_logical: Option<(String, String, Vec<(usize, usize)>)> = None;
    let mut ns_stack = SvgNsStack::new();
    while i < bytes.len() {
        let Some(rel) = src[i..].find('<') else {
            if let Some((_, ref mut logical, ref mut src_ranges)) = style_logical {
                push_xml_decoded_with_map(&src[i..], i, logical, src_ranges);
            }
            break;
        };
        if rel > 0
            && let Some((_, ref mut logical, ref mut src_ranges)) = style_logical
        {
            push_xml_decoded_with_map(&src[i..i + rel], i, logical, src_ranges);
        }
        let pos = i + rel;
        if src[pos..].starts_with("<!--") {
            let end = src[pos + 4..]
                .find("-->")
                .map_or(bytes.len(), |p| pos + 4 + p + 3);
            i = end;
            continue;
        }
        if src[pos..].starts_with("<![CDATA[") {
            let Some(p) = src[pos + 9..].find("]]>") else {
                // Unclosed CDATA: stop scanning conservatively without panicking on truncated input.
                break;
            };
            let inner_end = pos + 9 + p;
            let end = inner_end + 3;
            if let Some((_, ref mut logical, ref mut src_ranges)) = style_logical {
                // CDATA sections are literal text in XML and must NOT decode `&#...;` character refs.
                push_raw_with_map(&src[pos + 9..inner_end], pos + 9, logical, src_ranges);
            }
            i = end;
            continue;
        }
        if src[pos..].starts_with("<?") {
            let end = src[pos + 2..]
                .find("?>")
                .map_or(bytes.len(), |p| pos + 2 + p + 2);
            i = end;
            continue;
        }
        if src[pos..].starts_with("<!") {
            let end = src[pos..].find('>').map_or(bytes.len(), |p| pos + p + 1);
            i = end;
            continue;
        }
        // Scan balanced tag respecting quoted attributes.
        let mut cur = pos + 1;
        let mut quote: Option<u8> = None;
        while cur < bytes.len() {
            let b = bytes[cur];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => {
                    cur += 1;
                    break;
                }
                None => {}
            }
            cur += 1;
        }
        let tag = &src[pos..cur];
        if !tag.ends_with('>') {
            break;
        }
        let closing = tag.starts_with("</");
        let self_closing = !closing && tag.ends_with("/>");
        let name_start = if closing { 2 } else { 1 };
        let name_end = tag[name_start..]
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .map_or(tag.len(), |p| name_start + p);
        let name = &tag[name_start..name_end];
        if closing {
            if style_logical
                .as_ref()
                .is_some_and(|(open_name, _, _)| open_name == name)
                && let Some((_, logical, src_ranges)) = style_logical.take()
            {
                flush_logical_current_color(
                    &logical,
                    &src_ranges,
                    CssColorScanMode::Stylesheet,
                    &mut cb,
                );
            }
            ns_stack.pop(name);
            i = cur;
            continue;
        }
        // Scan attributes inside opening tag.
        let body_end = if self_closing {
            tag.len().saturating_sub(2)
        } else {
            tag.len().saturating_sub(1)
        };
        let tbytes = tag.as_bytes();
        let mut a = name_end;
        let mut parsed_attrs: Vec<(&str, usize, usize)> = Vec::new();
        let mut xmlns_attrs: Vec<(&str, &str)> = Vec::new();
        let mut smil_target_attr: Option<std::borrow::Cow<'_, str>> = None;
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
            if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
                xmlns_attrs.push((attr_name, &tag[vs..ve]));
            }
            if attr_name.eq_ignore_ascii_case("attributeName") {
                smil_target_attr = Some(decode_xml_attr_cow(tag[vs..ve].trim()));
            }
            if is_color_capable_attr(attr_name) {
                parsed_attrs.push((attr_name, vs, ve));
            }
            a = next_a;
        }
        let in_svg_elem = ns_stack.is_svg_elem_with_attrs(name, &xmlns_attrs);
        if style_logical.is_none() && in_svg_elem {
            for (attr_name, vs, ve) in parsed_attrs {
                if is_smil_value_attr(attr_name)
                    && let Some(ref target) = smil_target_attr
                    && !is_color_capable_css_prop(target.trim())
                {
                    continue;
                }
                let mode = if attr_name.eq_ignore_ascii_case("style") {
                    CssColorScanMode::InlineStyle
                } else {
                    CssColorScanMode::AttrValue
                };
                let raw_val = &tag[vs..ve];
                if raw_val.as_bytes().contains(&b'&') {
                    let mut logical = String::with_capacity(raw_val.len());
                    let mut src_ranges = Vec::with_capacity(raw_val.len());
                    push_xml_decoded_with_map(raw_val, pos + vs, &mut logical, &mut src_ranges);
                    flush_logical_current_color(&logical, &src_ranges, mode, &mut cb);
                } else {
                    scan_css_current_color(raw_val, pos + vs, mode, &mut |s, e| cb(s, e, true));
                }
            }
        }
        if !self_closing {
            ns_stack.push(name, &xmlns_attrs);
            if style_logical.is_none() && ns_stack.is_svg_style_tag(name) {
                style_logical = Some((name.to_owned(), String::new(), Vec::new()));
            }
        }
        i = cur;
    }
    if let Some((_, logical, src_ranges)) = style_logical.take() {
        flush_logical_current_color(
            &logical,
            &src_ranges,
            CssColorScanMode::Stylesheet,
            &mut cb,
        );
    }
}

pub(crate) fn has_current_color(markup: &str) -> bool {
    let mut found = false;
    scan_current_color_ranges(markup, |_, _, _| found = true);
    found
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VarScanMode {
    AttrValue,
    InlineStyle,
    Stylesheet,
}

#[derive(Clone, Debug)]
enum CustomPropOp {
    Set(String),
    Initial,
    Inherit,
}

type ElemRuleVarOps = (Vec<(String, CustomPropOp)>, Vec<(String, CustomPropOp)>);
type CssRuleCustomPropEntry = (
    Vec<String>,
    Option<CssNamespaces>,
    Vec<(String, CustomPropOp, bool)>,
);

#[derive(Clone, PartialEq, Eq)]
enum PropValidity {
    Valid,
    Missing,
    Cycle(String),
}

fn custom_prop_value_valid(
    val: &str,
    env: &std::collections::HashMap<String, Option<String>>,
    visiting: &mut HashSet<String>,
    depth: usize,
) -> PropValidity {
    if depth >= 16 {
        return PropValidity::Valid;
    }
    let bytes = val.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ident_before = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'-'
                || bytes[i - 1] == b'_'
                || !bytes[i - 1].is_ascii());
        if !ident_before && bytes[i..i + 4].eq_ignore_ascii_case(b"var(") {
            let content_start = i + 4;
            let mut cur = content_start;
            let mut paren = 1usize;
            let mut comma_pos: Option<usize> = None;
            while cur < bytes.len() && paren > 0 {
                let c = bytes[cur];
                if c == b'"' || c == b'\'' {
                    let q = c;
                    cur += 1;
                    while cur < bytes.len() {
                        if bytes[cur] == b'\\' && cur + 1 < bytes.len() {
                            cur += 2;
                            continue;
                        }
                        if bytes[cur] == q {
                            cur += 1;
                            break;
                        }
                        cur += 1;
                    }
                    continue;
                }
                if c == b'/' && cur + 1 < bytes.len() && bytes[cur + 1] == b'*' {
                    cur += 2;
                    while cur + 1 < bytes.len() && !(bytes[cur] == b'*' && bytes[cur + 1] == b'/') {
                        cur += 1;
                    }
                    cur = (cur + 2).min(bytes.len());
                    continue;
                }
                if c == b'(' {
                    paren += 1;
                } else if c == b')' {
                    paren -= 1;
                    if paren == 0 {
                        break;
                    }
                } else if c == b',' && paren == 1 && comma_pos.is_none() {
                    comma_pos = Some(cur);
                }
                cur += 1;
            }
            if paren == 0 {
                let name_end = comma_pos.unwrap_or(cur);
                let raw_name = strip_css_comments_preserve_quotes(&val[content_start..name_end]);
                let dep_trimmed = raw_name.trim();
                let dep_decoded;
                let dep_name = if dep_trimmed.contains('\\') {
                    dep_decoded = decode_css_ident(dep_trimmed);
                    dep_decoded.trim()
                } else {
                    dep_trimmed
                };
                if dep_name.starts_with("--") {
                    let dep_res = is_custom_prop_valid(dep_name, env, visiting, depth + 1);
                    match dep_res {
                        PropValidity::Valid => {
                            // CSS Custom Properties Level 1 §3: dependency cycles include `var()`
                            // references inside fallbacks even when the primary variable is valid.
                            if let Some(cp) = comma_pos {
                                let fb = &val[cp + 1..cur];
                                if let PropValidity::Cycle(root) =
                                    custom_prop_value_valid(fb, env, visiting, depth + 1)
                                    && visiting.contains(&root)
                                {
                                    return PropValidity::Cycle(root);
                                }
                            }
                        }
                        PropValidity::Cycle(root) if visiting.contains(&root) => {
                            return PropValidity::Cycle(root);
                        }
                        PropValidity::Missing | PropValidity::Cycle(_) => {
                            if let Some(cp) = comma_pos {
                                let fb = &val[cp + 1..cur];
                                match custom_prop_value_valid(fb, env, visiting, depth + 1) {
                                    PropValidity::Valid => {}
                                    other => return other,
                                }
                            } else {
                                return PropValidity::Missing;
                            }
                        }
                    }
                }
                i = cur + 1;
                continue;
            }
        }
        i += 1;
    }
    PropValidity::Valid
}

fn is_custom_prop_valid(
    name: &str,
    env: &std::collections::HashMap<String, Option<String>>,
    visiting: &mut HashSet<String>,
    depth: usize,
) -> PropValidity {
    if depth >= 16 {
        return PropValidity::Valid;
    }
    let Some(entry) = env.get(name) else {
        return PropValidity::Missing;
    };
    let Some(raw) = entry else {
        return PropValidity::Valid;
    };
    if !visiting.insert(name.to_owned()) {
        return PropValidity::Cycle(name.to_owned());
    }
    let res = custom_prop_value_valid(raw, env, visiting, depth + 1);
    visiting.remove(name);
    res
}

fn custom_prop_value_uses_current_color(
    val: &str,
    env: &std::collections::HashMap<String, Option<String>>,
    visiting: &mut HashSet<String>,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let bytes = val.as_bytes();
    let mut i = 0usize;
    let mut non_var_start = 0usize;
    let mut found_cc = false;
    let check_plain = |seg: &str| -> bool {
        let mut hit = false;
        scan_css_current_color(seg, 0, CssColorScanMode::AttrValue, &mut |_, _| hit = true);
        hit
    };
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_ch = val[i + 1..].chars().next().unwrap();
                    i += 1 + next_ch.len_utf8();
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"var(")
            && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
        {
            if check_plain(&val[non_var_start..i]) {
                return true;
            }
            let content_start = i + 4;
            let mut cur = content_start;
            let mut paren = 1usize;
            let mut comma_pos = None;
            while cur < bytes.len() && paren > 0 {
                let c = bytes[cur];
                if c == b'"' || c == b'\'' {
                    let q = c;
                    cur += 1;
                    while cur < bytes.len() {
                        if bytes[cur] == b'\\' && cur + 1 < bytes.len() {
                            let next_ch = val[cur + 1..].chars().next().unwrap();
                            cur += 1 + next_ch.len_utf8();
                            continue;
                        }
                        if bytes[cur] == q {
                            cur += 1;
                            break;
                        }
                        cur += 1;
                    }
                    continue;
                }
                if c == b'(' {
                    paren += 1;
                } else if c == b')' {
                    paren -= 1;
                    if paren == 0 {
                        break;
                    }
                } else if c == b',' && paren == 1 && comma_pos.is_none() {
                    comma_pos = Some(cur);
                }
                cur += 1;
            }
            if paren == 0 {
                let name_end = comma_pos.unwrap_or(cur);
                let raw_name = strip_css_comments_preserve_quotes(&val[content_start..name_end]);
                let dep_trimmed = raw_name.trim();
                let dep_decoded;
                let dep_name = if dep_trimmed.contains('\\') {
                    dep_decoded = decode_css_ident(dep_trimmed);
                    dep_decoded.trim()
                } else {
                    dep_trimmed
                };
                if dep_name.starts_with("--") {
                    let mut v_check = visiting.clone();
                    if is_custom_prop_valid(dep_name, env, &mut v_check, depth + 1)
                        == PropValidity::Valid
                    {
                        if let Some(Some(dep_raw)) = env.get(dep_name)
                            && visiting.insert(dep_name.to_owned())
                        {
                            let used = custom_prop_value_uses_current_color(
                                dep_raw,
                                env,
                                visiting,
                                depth + 1,
                            );
                            visiting.remove(dep_name);
                            if used {
                                return true;
                            }
                        }
                    } else if let Some(cp) = comma_pos
                        && custom_prop_value_uses_current_color(
                            &val[cp + 1..cur],
                            env,
                            visiting,
                            depth + 1,
                        )
                    {
                        return true;
                    }
                }
                i = cur + 1;
                non_var_start = i;
                continue;
            }
        }
        i += 1;
    }
    if non_var_start < val.len() && check_plain(&val[non_var_start..]) {
        found_cc = true;
    }
    found_cc
}

struct CollectedCustomProps {
    property_defined: HashSet<String>,
    keyframe_defined: HashSet<String>,
    conditional_defined: HashSet<String>,
    all_defined: HashSet<String>,
    /// Per-element matched stylesheet custom-property ops split into `(normal, important)`.
    elem_rule_vars: std::collections::HashMap<usize, ElemRuleVarOps>,
    style_texts: Vec<Cow<'static, str>>,
    use_target_ids: HashSet<String>,
}

fn collect_defined_custom_props(markup: &str) -> CollectedCustomProps {
    let mut property_defined = HashSet::new();
    let mut keyframe_defined = HashSet::new();
    let mut conditional_defined = HashSet::new();
    let mut all_defined = HashSet::new();
    let mut elem_rule_vars: std::collections::HashMap<usize, ElemRuleVarOps> =
        std::collections::HashMap::new();
    let mut style_texts = Vec::new();
    let mut use_target_ids = HashSet::new();
    let Ok(doc) = roxmltree::Document::parse_with_options(
        markup,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return CollectedCustomProps {
            property_defined,
            keyframe_defined,
            conditional_defined,
            all_defined,
            elem_rule_vars,
            style_texts,
            use_target_ids,
        };
    };
    let mut rule_custom_props: Vec<CssRuleCustomPropEntry> = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if tag == "style" {
            let media_attr = node.attribute("media").map(str::trim).unwrap_or("");
            if media_attr.eq_ignore_ascii_case("print")
                || media_attr.eq_ignore_ascii_case("speech")
                || media_attr.eq_ignore_ascii_case("not all")
            {
                continue;
            }
            let style_conditional_media = !(media_attr.is_empty()
                || media_attr.eq_ignore_ascii_case("all")
                || media_attr.eq_ignore_ascii_case("screen")
                || media_attr.eq_ignore_ascii_case("only screen")
                || media_attr.eq_ignore_ascii_case("only all"));
            let mut css = String::new();
            for ch in node.children() {
                if ch.is_text()
                    && let Some(t) = ch.text()
                {
                    css.push_str(t);
                }
            }
            let mut ns = CssNamespaces::default();
            collect_custom_props_in_css_depth(
                &css,
                true,
                style_conditional_media,
                &mut ns,
                &mut property_defined,
                &mut keyframe_defined,
                &mut conditional_defined,
                &mut all_defined,
                &mut rule_custom_props,
                0,
            );
            style_texts.push(Cow::Owned(css));
        } else if tag == "use"
            && let Some(href) = node
                .attribute("href")
                .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
            && let Some(id) = href.trim().strip_prefix('#')
            && !id.is_empty()
        {
            use_target_ids.insert(id.to_owned());
        }
        if let Some(st) = node.attribute("style") {
            for decl in parse_css_decls(st) {
                let vt = decl.value.trim();
                if decl.name.starts_with("--")
                    && !vt.eq_ignore_ascii_case("initial")
                    && !vt.eq_ignore_ascii_case("unset")
                    && !vt.eq_ignore_ascii_case("inherit")
                {
                    all_defined.insert(decl.name);
                }
            }
        }
    }
    if !rule_custom_props.is_empty() {
        for node in doc.descendants().filter(|n| n.is_element()) {
            let mut matched: Vec<((u16, u16, u16), usize, &[(String, CustomPropOp, bool)])> =
                Vec::new();
            for (rule_idx, (sels, ns, vars)) in rule_custom_props.iter().enumerate() {
                if let Some(best_spec) = sels
                    .iter()
                    .filter_map(|sel| {
                        crate::css::selector_specificity_if_matches_ns(sel, node, ns.as_ref())
                    })
                    .max()
                {
                    matched.push((best_spec, rule_idx, vars.as_slice()));
                }
            }
            if !matched.is_empty() {
                matched.sort_by_key(|&(spec, idx, _)| (spec, idx));
                let mut normal_ops = Vec::new();
                let mut imp_ops = Vec::new();
                for (_, _, vars) in matched {
                    for (name, op, imp) in vars {
                        if matches!(op, CustomPropOp::Set(_)) {
                            all_defined.insert(name.clone());
                        }
                        if *imp {
                            imp_ops.push((name.clone(), op.clone()));
                        } else {
                            normal_ops.push((name.clone(), op.clone()));
                        }
                    }
                }
                elem_rule_vars.insert(node.range().start, (normal_ops, imp_ops));
            }
        }
    }
    CollectedCustomProps {
        property_defined,
        keyframe_defined,
        conditional_defined,
        all_defined,
        elem_rule_vars,
        style_texts,
        use_target_ids,
    }
}

const MAX_CSS_NESTING_DEPTH: usize = 64;

#[allow(clippy::too_many_arguments)]
fn collect_custom_props_in_css_depth(
    css: &str,
    allow_namespace: bool,
    in_conditional_media: bool,
    namespaces: &mut CssNamespaces,
    property_out: &mut HashSet<String>,
    keyframe_out: &mut HashSet<String>,
    conditional_out: &mut HashSet<String>,
    all_out: &mut HashSet<String>,
    rules_out: &mut Vec<CssRuleCustomPropEntry>,
    depth: usize,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        match item {
            CssSheetItem::QualifiedRule { prelude, body } => {
                seen_non_ns = true;
                let mut vars: Vec<(String, CustomPropOp, bool)> = Vec::new();
                for decl in parse_css_decls(body) {
                    if decl.name.starts_with("--") {
                        let vt = decl.value.trim();
                        let op = if vt.eq_ignore_ascii_case("unset")
                            || vt.eq_ignore_ascii_case("inherit")
                        {
                            CustomPropOp::Inherit
                        } else if vt.eq_ignore_ascii_case("initial") {
                            CustomPropOp::Initial
                        } else {
                            if in_conditional_media {
                                all_out.insert(decl.name.clone());
                                conditional_out.insert(decl.name.clone());
                            }
                            CustomPropOp::Set(vt.to_owned())
                        };
                        if !in_conditional_media {
                            vars.push((decl.name, op, decl.important));
                        }
                    }
                }
                if !vars.is_empty() {
                    let sels: Vec<String> = split_css_selector_list(prelude)
                        .into_iter()
                        .map(str::to_owned)
                        .collect();
                    let ns_snap = (!namespaces.is_empty()).then(|| namespaces.clone());
                    rules_out.push((sels, ns_snap, vars));
                }
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if !seen_non_ns {
                    if let Some((prefix, uri)) = crate::css::parse_namespace_rule(&name, prelude) {
                        match prefix {
                            Some(p) => {
                                namespaces.prefixes.insert(p, uri);
                            }
                            None => {
                                namespaces.default_ns = Some(uri);
                            }
                        }
                        continue;
                    }
                    if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(inner),
            } => {
                seen_non_ns = true;
                if name.eq_ignore_ascii_case("property") {
                    let has_initial = parse_css_decls(inner).into_iter().any(|d| {
                        d.name.eq_ignore_ascii_case("initial-value")
                            && !d.value.trim().is_empty()
                    });
                    if has_initial {
                        let prop_clean = strip_css_comments_preserve_quotes(prelude);
                        let prop_trimmed = prop_clean.trim();
                        let prop_decoded;
                        let prop_name = if prop_trimmed.contains('\\') {
                            prop_decoded = decode_css_ident(prop_trimmed);
                            prop_decoded.trim()
                        } else {
                            prop_trimmed
                        };
                        if prop_name.starts_with("--") {
                            property_out.insert(prop_name.to_owned());
                            all_out.insert(prop_name.to_owned());
                        }
                    }
                } else if name.eq_ignore_ascii_case("keyframes")
                    || name.eq_ignore_ascii_case("-webkit-keyframes")
                {
                    for kf_item in parse_stylesheet_items(inner) {
                        if let CssSheetItem::QualifiedRule { body, .. } = kf_item {
                            for decl in parse_css_decls(body) {
                                let vt = decl.value.trim();
                                if decl.name.starts_with("--")
                                    && !vt.eq_ignore_ascii_case("initial")
                                    && !vt.eq_ignore_ascii_case("unset")
                                    && !vt.eq_ignore_ascii_case("inherit")
                                {
                                    keyframe_out.insert(decl.name.clone());
                                    all_out.insert(decl.name);
                                }
                            }
                        }
                    }
                } else if name.eq_ignore_ascii_case("media") {
                    let p = prelude.trim();
                    if p.eq_ignore_ascii_case("print")
                        || p.eq_ignore_ascii_case("speech")
                        || p.eq_ignore_ascii_case("not all")
                    {
                        continue;
                    }
                    let unconditional = p.is_empty()
                        || p.eq_ignore_ascii_case("all")
                        || p.eq_ignore_ascii_case("screen")
                        || p.eq_ignore_ascii_case("only screen")
                        || p.eq_ignore_ascii_case("only all");
                    collect_custom_props_in_css_depth(
                        inner,
                        false,
                        in_conditional_media || !unconditional,
                        namespaces,
                        property_out,
                        keyframe_out,
                        conditional_out,
                        all_out,
                        rules_out,
                        depth + 1,
                    );
                } else {
                    let is_cond = in_conditional_media || name.eq_ignore_ascii_case("supports");
                    collect_custom_props_in_css_depth(
                        inner,
                        false,
                        is_cond,
                        namespaces,
                        property_out,
                        keyframe_out,
                        conditional_out,
                        all_out,
                        rules_out,
                        depth + 1,
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CssVarStyleState {
    brace_depth: usize,
    in_value: bool,
    in_custom_prop: bool,
    prop_prefix: [u8; 2],
    prop_prefix_len: u8,
    in_comment: bool,
    in_quote: Option<u8>,
}

impl CssVarStyleState {
    const fn new(mode: VarScanMode) -> Self {
        Self {
            brace_depth: 0,
            in_value: matches!(mode, VarScanMode::AttrValue),
            in_custom_prop: false,
            prop_prefix: [0, 0],
            prop_prefix_len: 0,
            in_comment: false,
            in_quote: None,
        }
    }

    fn reset_prop(&mut self) {
        self.in_value = false;
        self.in_custom_prop = false;
        self.prop_prefix = [0, 0];
        self.prop_prefix_len = 0;
    }

    fn push_prop_byte(&mut self, b: u8) {
        if !b.is_ascii_whitespace() && self.prop_prefix_len < 2 {
            self.prop_prefix[self.prop_prefix_len as usize] = b;
            self.prop_prefix_len += 1;
        }
    }
}

fn resolve_css_vars_in_slice<'a>(
    src: &'a str,
    mode: VarScanMode,
    defined_vars: &HashSet<String>,
) -> std::borrow::Cow<'a, str> {
    let mut state = CssVarStyleState::new(mode);
    resolve_css_vars_in_slice_with_state_depth(src, mode, defined_vars, &mut state, 0)
}

const MAX_CSS_VAR_FALLBACK_DEPTH: usize = 32;

fn resolve_css_vars_in_slice_with_state<'a>(
    src: &'a str,
    mode: VarScanMode,
    defined_vars: &HashSet<String>,
    state: &mut CssVarStyleState,
) -> std::borrow::Cow<'a, str> {
    resolve_css_vars_in_slice_with_state_depth(src, mode, defined_vars, state, 0)
}

fn resolve_css_vars_in_slice_with_state_depth<'a>(
    src: &'a str,
    mode: VarScanMode,
    defined_vars: &HashSet<String>,
    state: &mut CssVarStyleState,
    var_depth: usize,
) -> std::borrow::Cow<'a, str> {
    if var_depth >= MAX_CSS_VAR_FALLBACK_DEPTH {
        return std::borrow::Cow::Borrowed(src);
    }
    const VAR_OPEN: &[u8] = b"var(";
    let bytes = src.as_bytes();
    let has_var = bytes
        .windows(VAR_OPEN.len())
        .any(|window| window.eq_ignore_ascii_case(VAR_OPEN));
    if !has_var && !matches!(mode, VarScanMode::Stylesheet) {
        return std::borrow::Cow::Borrowed(src);
    }

    let track_css_blocks = !matches!(mode, VarScanMode::AttrValue);
    let mut out = if has_var {
        String::with_capacity(src.len())
    } else {
        String::new()
    };
    let mut copied = 0usize;
    let mut index = 0usize;
    let mut replaced = false;

    while index < bytes.len() {
        if state.in_comment {
            if index + 1 < bytes.len() && bytes[index] == b'*' && bytes[index + 1] == b'/' {
                state.in_comment = false;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(q) = state.in_quote {
            if bytes[index] == b'\\' && index + 1 < bytes.len() {
                let next_ch = src[index + 1..].chars().next().unwrap();
                index += 1 + next_ch.len_utf8();
                continue;
            }
            if bytes[index] == q {
                state.in_quote = None;
                index += 1;
                continue;
            }
            let ch = src[index..].chars().next().unwrap();
            index += ch.len_utf8();
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            state.in_comment = true;
            index += 2;
            continue;
        }
        if bytes[index] == b'"' || bytes[index] == b'\'' {
            state.in_quote = Some(bytes[index]);
            index += 1;
            continue;
        }
        if track_css_blocks {
            match mode {
                VarScanMode::InlineStyle => {
                    if bytes[index] == b':' && !state.in_value {
                        state.in_custom_prop =
                            state.prop_prefix_len == 2 && state.prop_prefix == *b"--";
                        state.in_value = true;
                        index += 1;
                        continue;
                    }
                    if bytes[index] == b';' {
                        state.reset_prop();
                        index += 1;
                        continue;
                    }
                    if !state.in_value {
                        state.push_prop_byte(bytes[index]);
                    }
                }
                VarScanMode::Stylesheet => {
                    if bytes[index] == b'{' {
                        state.brace_depth += 1;
                        state.reset_prop();
                        index += 1;
                        continue;
                    }
                    if bytes[index] == b'}' {
                        state.brace_depth = state.brace_depth.saturating_sub(1);
                        state.reset_prop();
                        index += 1;
                        continue;
                    }
                    if state.brace_depth > 0 {
                        if bytes[index] == b':' && !state.in_value {
                            state.in_custom_prop =
                                state.prop_prefix_len == 2 && state.prop_prefix == *b"--";
                            state.in_value = true;
                            index += 1;
                            continue;
                        }
                        if bytes[index] == b';' {
                            state.reset_prop();
                            index += 1;
                            continue;
                        }
                        if !state.in_value {
                            state.push_prop_byte(bytes[index]);
                        }
                    }
                }
                VarScanMode::AttrValue => {}
            }
        }
        let allow_expand = match mode {
            VarScanMode::AttrValue => true,
            VarScanMode::InlineStyle => state.in_value && !state.in_custom_prop,
            VarScanMode::Stylesheet => {
                state.brace_depth > 0 && state.in_value && !state.in_custom_prop
            }
        };
        if allow_expand
            && index + VAR_OPEN.len() <= bytes.len()
            && bytes[index..index + VAR_OPEN.len()].eq_ignore_ascii_case(VAR_OPEN)
            && (index == 0 || !is_css_ident_byte(bytes[index - 1]))
        {
            let mut cursor = index + 4; // after `var(`
            let mut depth = 1usize;
            let mut comma_pos = None;
            while cursor < bytes.len() && depth > 0 {
                if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'*' {
                    cursor += 2;
                    while cursor + 1 < bytes.len()
                        && !(bytes[cursor] == b'*' && bytes[cursor + 1] == b'/')
                    {
                        cursor += 1;
                    }
                    cursor = (cursor + 2).min(bytes.len());
                    continue;
                }
                if bytes[cursor] == b'"' || bytes[cursor] == b'\'' {
                    let q = bytes[cursor];
                    cursor += 1;
                    while cursor < bytes.len() {
                        if bytes[cursor] == b'\\' && cursor + 1 < bytes.len() {
                            let next_ch = src[cursor + 1..].chars().next().unwrap();
                            cursor += 1 + next_ch.len_utf8();
                            continue;
                        }
                        if bytes[cursor] == q {
                            cursor += 1;
                            break;
                        }
                        let ch = src[cursor..].chars().next().unwrap();
                        cursor += ch.len_utf8();
                    }
                    continue;
                }
                if bytes[cursor] == b'\\' && cursor + 1 < bytes.len() {
                    let next_ch = src[cursor + 1..].chars().next().unwrap();
                    cursor += 1 + next_ch.len_utf8();
                    continue;
                }
                match bytes[cursor] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    b',' if depth == 1 && comma_pos.is_none() => {
                        comma_pos = Some(cursor);
                    }
                    _ => {}
                }
                cursor += 1;
            }
            if depth == 0
                && let Some(comma) = comma_pos
            {
                let var_name_clean = strip_css_comments_preserve_quotes(&src[index + 4..comma]);
                let var_name_decoded = decode_xml_attr_cow(var_name_clean.trim());
                let var_name_trimmed = var_name_decoded.trim();
                let var_name_css;
                let var_name = if var_name_trimmed.contains('\\') {
                    var_name_css = decode_css_ident(var_name_trimmed);
                    var_name_css.trim()
                } else {
                    var_name_trimmed
                };
                if var_name.starts_with("--") && !defined_vars.contains(var_name) {
                    // Iteratively peel directly-nested `var(--x, var(--y, ...))` wrappers in O(1) stack
                    // so arbitrarily deep fallback chains resolve completely without overflowing the stack.
                    let mut fallback_raw = src[comma + 1..cursor].trim();
                    loop {
                        let fb = fallback_raw.as_bytes();
                        if fb.len() >= 6
                            && fb[..4].eq_ignore_ascii_case(b"var(")
                            && fb[fb.len() - 1] == b')'
                        {
                            let mut d = 1usize;
                            let mut cpos = None;
                            let mut q: Option<u8> = None;
                            let mut k = 4usize;
                            while k < fb.len() {
                                if let Some(qc) = q {
                                    if fb[k] == b'\\' && k + 1 < fb.len() {
                                        k += 2;
                                        continue;
                                    }
                                    if fb[k] == qc {
                                        q = None;
                                    }
                                    k += 1;
                                    continue;
                                }
                                if fb[k] == b'\\' && k + 1 < fb.len() {
                                    k += 2;
                                    continue;
                                }
                                if k + 1 < fb.len() && fb[k] == b'/' && fb[k + 1] == b'*' {
                                    k += 2;
                                    while k + 1 < fb.len()
                                        && !(fb[k] == b'*' && fb[k + 1] == b'/')
                                    {
                                        k += 1;
                                    }
                                    k = (k + 2).min(fb.len());
                                    continue;
                                }
                                match fb[k] {
                                    b'"' | b'\'' => q = Some(fb[k]),
                                    b'(' => d += 1,
                                    b')' => {
                                        d -= 1;
                                        if d == 0 {
                                            break;
                                        }
                                    }
                                    b',' if d == 1 && cpos.is_none() => cpos = Some(k),
                                    _ => {}
                                }
                                k += 1;
                            }
                            if d == 0
                                && k == fb.len() - 1
                                && let Some(cp) = cpos
                            {
                                let vn_clean = strip_css_comments_preserve_quotes(
                                    &fallback_raw[4..cp],
                                );
                                let vn_dec = decode_xml_attr_cow(vn_clean.trim());
                                let vn_trim = vn_dec.trim();
                                let vn_css;
                                let vn = if vn_trim.contains('\\') {
                                    vn_css = decode_css_ident(vn_trim);
                                    vn_css.trim()
                                } else {
                                    vn_trim
                                };
                                if vn.starts_with("--") && !defined_vars.contains(vn) {
                                    fallback_raw = fallback_raw[cp + 1..k].trim();
                                    continue;
                                }
                            }
                        }
                        break;
                    }
                    let mut fb_state = CssVarStyleState::new(VarScanMode::AttrValue);
                    let fallback = resolve_css_vars_in_slice_with_state_depth(
                        fallback_raw,
                        VarScanMode::AttrValue,
                        defined_vars,
                        &mut fb_state,
                        var_depth + 1,
                    );
                    if !fallback.is_empty() {
                        out.push_str(&src[copied..index]);
                        out.push_str(&fallback);
                        // Preserve CSS token boundary so e.g. `var(--w, 5)px` never merges
                        // into a valid `5px` dimension token.
                        let next_byte = bytes.get(cursor + 1).copied();
                        let last_byte = fallback.as_bytes().last().copied();
                        let merges_token = matches!(
                            (last_byte, next_byte),
                            (Some(a), Some(b))
                                if (a.is_ascii_alphanumeric() || a == b'_' || a == b'-' || !a.is_ascii())
                                    && (b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'%' || b == b'.' || !b.is_ascii())
                        );
                        if merges_token {
                            out.push_str("/**/");
                        }
                        index = cursor + 1;
                        copied = index;
                        replaced = true;
                        continue;
                    }
                }
            }
            index += VAR_OPEN.len();
            continue;
        }
        index += 1;
    }

    if !replaced {
        return std::borrow::Cow::Borrowed(src);
    }
    out.push_str(&src[copied..]);
    std::borrow::Cow::Owned(out)
}

/// Resolves CSS custom-property fallback expressions (`var(--name, fallback)`)
/// to their trimmed fallback value inside CSS/presentation attributes and `<style>` blocks,
/// leaving XML text (`<title>`, `<text>`, etc.), comments, selectors, defined custom properties,
/// and attribute-selector targets untouched.
pub(crate) fn resolve_css_var_fallbacks(markup: &str) -> std::borrow::Cow<'_, str> {
    resolve_css_var_fallbacks_with_status(markup).0
}

fn resolve_css_var_fallbacks_with_status(markup: &str) -> (std::borrow::Cow<'_, str>, bool) {
    const VAR_OPEN: &[u8] = b"var(";
    let bytes = markup.as_bytes();
    if !bytes
        .windows(VAR_OPEN.len())
        .any(|window| window.eq_ignore_ascii_case(VAR_OPEN))
        && !markup.contains("&#")
    {
        return (std::borrow::Cow::Borrowed(markup), false);
    }

    let collected = collect_defined_custom_props(markup);
    let property_defined = collected.property_defined;
    let keyframe_defined = collected.keyframe_defined;
    let conditional_defined = collected.conditional_defined;
    let mut stylesheet_defined = property_defined.clone();
    stylesheet_defined.extend(keyframe_defined.iter().cloned());
    stylesheet_defined.extend(conditional_defined.iter().cloned());
    let all_defined_vars = collected.all_defined;
    let elem_rule_vars = collected.elem_rule_vars;
    let style_texts = collected.style_texts;
    let use_target_ids = collected.use_target_ids;
    let mut skipped_cc_var = false;
    let mut out = String::with_capacity(markup.len());
    let mut copied = 0usize;
    let mut replaced = false;
    let mut i = 0usize;
    let mut style_tag_name: Option<String> = None;
    let mut style_state = CssVarStyleState::new(VarScanMode::Stylesheet);
    let mut ns_stack = SvgNsStack::new();
    let mut inline_var_stack: Vec<(String, Option<HashSet<String>>, bool)> = Vec::new();

    while i < bytes.len() {
        let in_style = style_tag_name.is_some();
        let Some(rel) = markup[i..].find('<') else {
            if in_style {
                let raw_chunk = &markup[i..];
                let decoded = decode_xml_attr_cow(raw_chunk);
                let res = resolve_css_vars_in_slice_with_state(
                    decoded.as_ref(),
                    VarScanMode::Stylesheet,
                    &all_defined_vars,
                    &mut style_state,
                );
                if let std::borrow::Cow::Owned(rep) = res {
                    out.push_str(&markup[copied..i]);
                    push_xml_escaped(&mut out, &rep, false);
                    copied = bytes.len();
                    replaced = true;
                }
            }
            break;
        };
        if in_style && rel > 0 {
            let chunk = &markup[i..i + rel];
            let decoded = decode_xml_attr_cow(chunk);
            if let std::borrow::Cow::Owned(rep) = resolve_css_vars_in_slice_with_state(
                decoded.as_ref(),
                VarScanMode::Stylesheet,
                &all_defined_vars,
                &mut style_state,
            ) {
                out.push_str(&markup[copied..i]);
                push_xml_escaped(&mut out, &rep, false);
                copied = i + rel;
                replaced = true;
            }
        }
        let pos = i + rel;
        if markup[pos..].starts_with("<!--") {
            let end = markup[pos + 4..]
                .find("-->")
                .map_or(bytes.len(), |p| pos + 4 + p + 3);
            i = end;
            continue;
        }
        if markup[pos..].starts_with("<![CDATA[") {
            let Some(p) = markup[pos + 9..].find("]]>") else {
                break;
            };
            let inner_end = pos + 9 + p;
            let end = inner_end + 3;
            if in_style
                && let std::borrow::Cow::Owned(rep) = resolve_css_vars_in_slice_with_state(
                    &markup[pos + 9..inner_end],
                    VarScanMode::Stylesheet,
                    &all_defined_vars,
                    &mut style_state,
                )
            {
                out.push_str(&markup[copied..pos + 9]);
                out.push_str(&rep);
                copied = inner_end;
                replaced = true;
            }
            i = end;
            continue;
        }
        if markup[pos..].starts_with("<?") || markup[pos..].starts_with("<!") {
            let end = markup[pos..].find('>').map_or(bytes.len(), |p| pos + p + 1);
            i = end;
            continue;
        }
        let mut cur = pos + 1;
        let mut quote: Option<u8> = None;
        while cur < bytes.len() {
            let b = bytes[cur];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => {
                    cur += 1;
                    break;
                }
                None => {}
            }
            cur += 1;
        }
        let tag = &markup[pos..cur];
        if !tag.ends_with('>') {
            break;
        }
        let closing = tag.starts_with("</");
        let self_closing = !closing && tag.ends_with("/>");
        let name_start = if closing { 2 } else { 1 };
        let name_end = tag[name_start..]
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .map_or(tag.len(), |p| name_start + p);
        let name = &tag[name_start..name_end];
        if closing {
            if style_tag_name.as_deref() == Some(name) {
                style_tag_name = None;
                style_state = CssVarStyleState::new(VarScanMode::Stylesheet);
            }
            ns_stack.pop(name);
            if let Some(pos_match) = inline_var_stack.iter().rposition(|(n, _, _)| n == name) {
                inline_var_stack.truncate(pos_match);
            }
            i = cur;
            continue;
        }
        let body_end = if self_closing {
            tag.len().saturating_sub(2)
        } else {
            tag.len().saturating_sub(1)
        };
        let tbytes = tag.as_bytes();
        let mut a = name_end;
        let mut xmlns_attrs: Vec<(&str, &str)> = Vec::new();
        let mut smil_target_attr: Option<std::borrow::Cow<'_, str>> = None;
        let mut elem_id: Option<std::borrow::Cow<'_, str>> = None;
        let (mut local_inline_vars, rule_imp_vars): ElemRuleVarOps =
            elem_rule_vars.get(&pos).cloned().unwrap_or_default();
        let mut inline_imp_vars: Vec<(String, CustomPropOp)> = Vec::new();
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
            if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
                xmlns_attrs.push((attr_name, &tag[vs..ve]));
            } else if attr_name == "attributeName" {
                smil_target_attr = Some(decode_xml_attr_cow(&tag[vs..ve]));
            } else if attr_name == "id" {
                elem_id = Some(decode_xml_attr_cow(&tag[vs..ve]));
            } else if attr_name.eq_ignore_ascii_case("style") {
                let decoded_st = decode_xml_attr_cow(&tag[vs..ve]);
                for decl in parse_css_decls(decoded_st.as_ref()) {
                    if decl.name.starts_with("--") {
                        let vt = decl.value.trim();
                        let op = if vt.eq_ignore_ascii_case("unset")
                            || vt.eq_ignore_ascii_case("inherit")
                        {
                            CustomPropOp::Inherit
                        } else if vt.eq_ignore_ascii_case("initial") {
                            CustomPropOp::Initial
                        } else {
                            CustomPropOp::Set(vt.to_owned())
                        };
                        if decl.important {
                            inline_imp_vars.push((decl.name, op));
                        } else {
                            local_inline_vars.push((decl.name, op));
                        }
                    }
                }
            }
            a = next_a;
        }
        // CSS Cascade Level 4 order: stylesheet normal -> inline normal -> stylesheet !important -> inline !important.
        // Collapse per-element ops so a higher-precedence `inherit` cancels a lower-precedence `initial` on the same element.
        local_inline_vars.extend(rule_imp_vars);
        local_inline_vars.extend(inline_imp_vars);
        let resolved_elem_vars: Vec<(String, CustomPropOp)> = if local_inline_vars.is_empty() {
            Vec::new()
        } else {
            let mut winning: std::collections::HashMap<String, CustomPropOp> =
                std::collections::HashMap::new();
            for (k, op) in local_inline_vars {
                winning.insert(k, op);
            }
            winning.into_iter().collect()
        };
        let is_svg_elem = ns_stack.is_svg_elem_with_attrs(name, &xmlns_attrs);
        let local_tag_name = name.rsplit_once(':').map_or(name, |(_, l)| l);
        let is_inert_tag = is_inert_container_tag(local_tag_name)
            || elem_id
                .as_deref()
                .is_some_and(|id| use_target_ids.contains(id));
        let is_smil_elem = matches!(
            local_tag_name,
            "animate" | "set" | "animateColor" | "animateTransform" | "animateMotion"
        );
        let mut elem_computed_valid: Option<HashSet<String>> = None;
        if is_svg_elem && !in_style {
            let in_inert_scope = is_inert_tag || inline_var_stack.iter().any(|(_, _, inert)| *inert);
            let parent_valid: &HashSet<String> = inline_var_stack
                .iter()
                .rev()
                .find_map(|(_, v, _)| v.as_ref())
                .unwrap_or(&stylesheet_defined);
            if in_inert_scope && !resolved_elem_vars.is_empty() {
                let mut inert_env: std::collections::HashMap<String, Option<String>> =
                    std::collections::HashMap::with_capacity(resolved_elem_vars.len());
                for (v, op) in &resolved_elem_vars {
                    if let CustomPropOp::Set(raw) = op {
                        inert_env.insert(v.clone(), Some(raw.clone()));
                    }
                }
                let mut visiting = HashSet::new();
                for (k, v) in &inert_env {
                    if let Some(raw_v) = v {
                        visiting.clear();
                        visiting.insert(k.clone());
                        if custom_prop_value_uses_current_color(raw_v, &inert_env, &mut visiting, 0)
                        {
                            skipped_cc_var = true;
                            break;
                        }
                    }
                }
            }
            let scoped_vars_owned: Option<HashSet<String>> =
                if in_inert_scope || resolved_elem_vars.is_empty() {
                    None
                } else {
                // Inherit the parent element's already-computed valid custom properties as opaque
                // valid values so child overrides (e.g. `--base: initial`) never retroactively
                // invalidate an already-computed inherited custom property (`--ink: var(--base)`).
                let mut env: std::collections::HashMap<String, Option<String>> =
                    std::collections::HashMap::with_capacity(
                        parent_valid.len() + resolved_elem_vars.len(),
                    );
                for name in parent_valid {
                    env.insert(name.clone(), None);
                }
                for (v, op) in &resolved_elem_vars {
                    match op {
                        CustomPropOp::Set(raw) => {
                            env.insert(v.clone(), Some(raw.clone()));
                        }
                        CustomPropOp::Initial => {
                            if !property_defined.contains(v) {
                                env.remove(v);
                            }
                        }
                        CustomPropOp::Inherit => {}
                    }
                }
                let mut set = HashSet::new();
                let mut visiting = HashSet::new();
                for k in env.keys() {
                    visiting.clear();
                    if is_custom_prop_valid(k, &env, &mut visiting, 0) == PropValidity::Valid {
                        set.insert(k.clone());
                        if let Some(Some(raw_v)) = env.get(k) {
                            visiting.clear();
                            visiting.insert(k.clone());
                            if custom_prop_value_uses_current_color(raw_v, &env, &mut visiting, 0) {
                                skipped_cc_var = true;
                            }
                        }
                    }
                }
                Some(set)
            };
            let active_defined: &HashSet<String> = if in_inert_scope {
                &all_defined_vars
            } else if let Some(ref set) = scoped_vars_owned {
                set
            } else {
                parent_valid
            };
            let mut a2 = 1 + name_end;
            while a2 < body_end {
                while a2 < body_end && tbytes[a2].is_ascii_whitespace() {
                    a2 += 1;
                }
                if a2 >= body_end {
                    break;
                }
                let ns = a2;
                while a2 < body_end
                    && !tbytes[a2].is_ascii_whitespace()
                    && tbytes[a2] != b'='
                    && tbytes[a2] != b'/'
                {
                    a2 += 1;
                }
                let attr_name = &tag[ns..a2];
                if a2 == ns {
                    a2 += 1;
                    continue;
                }
                while a2 < body_end && tbytes[a2].is_ascii_whitespace() {
                    a2 += 1;
                }
                if a2 >= body_end || tbytes[a2] != b'=' {
                    continue;
                }
                a2 += 1;
                while a2 < body_end && tbytes[a2].is_ascii_whitespace() {
                    a2 += 1;
                }
                if a2 >= body_end {
                    break;
                }
                let (vs, ve, next_a) = if tbytes[a2] == b'"' || tbytes[a2] == b'\'' {
                    let q = tbytes[a2];
                    let s = a2 + 1;
                    let mut e = s;
                    while e < body_end && tbytes[e] != q {
                        e += 1;
                    }
                    (s, e, (e + 1).min(body_end))
                } else {
                    let s = a2;
                    let mut e = s;
                    while e < body_end && !tbytes[e].is_ascii_whitespace() {
                        e += 1;
                    }
                    (s, e, e)
                };
                let attr_var_ok = if is_smil_value_attr(attr_name) {
                    is_smil_elem
                        && smil_target_attr.as_deref().is_some_and(|target| {
                            let t = target.trim();
                            is_css_var_capable_attr(t)
                                && !is_smil_value_attr(t)
                                && !t.eq_ignore_ascii_case("style")
                        })
                } else {
                    is_css_var_capable_attr(attr_name)
                };
                if attr_var_ok {
                    let mode = if attr_name.eq_ignore_ascii_case("style") {
                        VarScanMode::InlineStyle
                    } else {
                        VarScanMode::AttrValue
                    };
                    let raw_attr = &tag[vs..ve];
                    let decoded_attr = decode_xml_attr_cow(raw_attr);
                    let mut effective_attr = decoded_attr.as_ref().to_owned();
                    if let std::borrow::Cow::Owned(rep) =
                        resolve_css_vars_in_slice(decoded_attr.as_ref(), mode, active_defined)
                    {
                        if style_texts_have_attr_selector(&style_texts, attr_name) {
                            let cc_mode = if attr_name.eq_ignore_ascii_case("style") {
                                CssColorScanMode::InlineStyle
                            } else {
                                CssColorScanMode::AttrValue
                            };
                            scan_css_current_color(&rep, 0, cc_mode, &mut |_, _| {
                                skipped_cc_var = true;
                            });
                        } else {
                            out.push_str(&markup[copied..pos + vs]);
                            let single_quoted = vs > 0 && tbytes[vs - 1] == b'\'';
                            if single_quoted {
                                for ch in rep.chars() {
                                    if ch == '\'' {
                                        out.push_str("&apos;");
                                    } else {
                                        let mut buf = [0u8; 4];
                                        push_xml_escaped(&mut out, ch.encode_utf8(&mut buf), true);
                                    }
                                }
                            } else {
                                push_xml_escaped(&mut out, &rep, true);
                            }
                            copied = pos + ve;
                            replaced = true;
                            effective_attr = rep;
                        }
                    }
                    if (in_inert_scope
                        || !keyframe_defined.is_empty()
                        || !conditional_defined.is_empty())
                        && let std::borrow::Cow::Owned(fallback_rep) = resolve_css_vars_in_slice(
                            &effective_attr,
                            mode,
                            &property_defined,
                        )
                    {
                        let cc_mode = if attr_name.eq_ignore_ascii_case("style") {
                            CssColorScanMode::InlineStyle
                        } else {
                            CssColorScanMode::AttrValue
                        };
                        scan_css_current_color(&fallback_rep, 0, cc_mode, &mut |_, _| {
                            skipped_cc_var = true;
                        });
                    }
                }
                a2 = next_a;
            }
            elem_computed_valid = scoped_vars_owned;
        }
        if !self_closing {
            ns_stack.push(name, &xmlns_attrs);
            inline_var_stack.push((name.to_owned(), elem_computed_valid, is_inert_tag));
            if style_tag_name.is_none() && ns_stack.is_svg_style_tag(name) {
                style_tag_name = Some(name.to_owned());
                style_state = CssVarStyleState::new(VarScanMode::Stylesheet);
            }
        }
        i = cur;
    }

    if !conditional_defined.is_empty() || !keyframe_defined.is_empty() {
        for css in &style_texts {
            if let std::borrow::Cow::Owned(fallback_rep) = resolve_css_vars_in_slice(
                css.as_ref(),
                VarScanMode::Stylesheet,
                &property_defined,
            ) {
                scan_css_current_color(&fallback_rep, 0, CssColorScanMode::Stylesheet, &mut |_, _| {
                    skipped_cc_var = true;
                });
            }
        }
    }
    if !replaced {
        return (std::borrow::Cow::Borrowed(markup), skipped_cc_var);
    }
    out.push_str(&markup[copied..]);
    (std::borrow::Cow::Owned(out), skipped_cc_var)
}

enum CurrentColorStrategy {
    DirectReplace,
    InjectRootColorAttr(usize),
    InjectRootStyleColor(usize),
    Blocked,
}

fn find_root_open_tag_insert_pos(src: &str, doc: &roxmltree::Document<'_>) -> Option<usize> {
    let start = doc.root_element().range().start;
    let bytes = src.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => {
                return Some(if i > start && bytes[i - 1] == b'/' {
                    i - 1
                } else {
                    i
                });
            }
            None => {}
        }
        i += 1;
    }
    None
}

fn choose_current_color_strategy(src: &str, force_attr_conflict: bool) -> CurrentColorStrategy {
    // R37-10: Check for `&` as well as `[` so XML character references like `&#91;` / `&#x5b;`
    // inside `<style>` still go through XML-decoded selector inspection.
    if !force_attr_conflict
        && ((!src.contains('[') && !src.contains('&'))
            || !src
                .as_bytes()
                .windows(5)
                .any(|w| w.eq_ignore_ascii_case(b"style")))
    {
        return CurrentColorStrategy::DirectReplace;
    }
    let Ok(doc) = roxmltree::Document::parse_with_options(
        src,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return CurrentColorStrategy::DirectReplace;
    };
    let style_texts = collect_style_texts(&doc);
    if style_texts.is_empty() && !force_attr_conflict {
        return CurrentColorStrategy::DirectReplace;
    }

    let mut has_attr_conflict = false;
    for node in doc.descendants().filter(|n| n.is_element()) {
        let smil_target = node.attribute("attributeName").map(str::trim);
        for attr in node.attributes() {
            let name = attr.name();
            if !is_color_capable_attr(name) {
                continue;
            }
            if is_smil_value_attr(name)
                && let Some(target) = smil_target
                && !is_color_capable_css_prop(target)
            {
                continue;
            }
            let mode = if name.eq_ignore_ascii_case("style") {
                CssColorScanMode::InlineStyle
            } else {
                CssColorScanMode::AttrValue
            };
            let mut has_cc = false;
            scan_css_current_color(attr.value(), 0, mode, &mut |_, _| has_cc = true);
            if has_cc && style_texts_have_attr_selector(&style_texts, name) {
                has_attr_conflict = true;
                break;
            }
        }
        if has_attr_conflict {
            break;
        }
    }
    if !has_attr_conflict && !force_attr_conflict {
        return CurrentColorStrategy::DirectReplace;
    }

    // R36-15: Direct in-place replacement would mutate an attribute referenced by a
    // CSS attribute selector (e.g. `stop[stop-color^="#"] { stop-opacity:0 }`).
    // Inject inherited `color` on the root `<svg>` when safe; otherwise preserve
    // the original markup instead of activating unintended selectors.
    let node_declares_color = |n: roxmltree::Node<'_, '_>| -> bool {
        n.attribute("color").is_some()
            || n.attribute("style").is_some_and(|st| {
                let mut has_color = false;
                apply_style_decls(st, |p, _| {
                    if p.eq_ignore_ascii_case("color") || p.eq_ignore_ascii_case("all") {
                        has_color = true;
                    }
                });
                has_color
            })
            || n.children().any(|c| {
                c.is_element()
                    && matches!(c.tag_name().name(), "animate" | "set")
                    && c.attribute("attributeName")
                        .is_some_and(|a| a.trim().eq_ignore_ascii_case("color"))
            })
    };
    let node_uses_cc_or_var = |n: roxmltree::Node<'_, '_>| -> bool {
        n.attributes().any(|a| {
            let v = a.value();
            v.as_bytes()
                .windows(12)
                .any(|w| w.eq_ignore_ascii_case(b"currentcolor"))
                || v.as_bytes()
                    .windows(4)
                    .any(|w| w.eq_ignore_ascii_case(b"var("))
        })
    };
    let any_smil_href_color = doc.descendants().filter(|n| n.is_element()).any(|n| {
        matches!(n.tag_name().name(), "animate" | "set")
            && n.attribute("attributeName")
                .is_some_and(|a| a.trim().eq_ignore_ascii_case("color"))
            && (n.attribute("href").is_some()
                || n.attribute(("http://www.w3.org/1999/xlink", "href"))
                    .is_some())
    });
    let any_color_declared = style_texts.iter().any(|css| {
        style_text_declares_any_prop(css, &|p| {
            p.eq_ignore_ascii_case("color") || p.eq_ignore_ascii_case("all")
        })
    }) || any_smil_href_color
        || node_declares_color(doc.root_element())
        || doc.descendants().filter(|n| n.is_element()).any(|n| {
            node_uses_cc_or_var(n)
                && n.ancestors()
                    .filter(|a| a.is_element())
                    .any(node_declares_color)
        });
    if any_color_declared {
        return CurrentColorStrategy::Blocked;
    }
    let Some(insert_pos) = find_root_open_tag_insert_pos(src, &doc) else {
        return CurrentColorStrategy::Blocked;
    };
    if !style_texts_have_attr_selector(&style_texts, "color") {
        return CurrentColorStrategy::InjectRootColorAttr(insert_pos);
    }
    if !style_texts_have_attr_selector(&style_texts, "style")
        && doc.root_element().attribute("style").is_none()
    {
        return CurrentColorStrategy::InjectRootStyleColor(insert_pos);
    }
    CurrentColorStrategy::Blocked
}

/// Replaces every ASCII case-insensitive `currentColor` keyword with `color`,
/// first unwrapping any CSS `var(--..., fallback)` paint fallbacks.
///
/// Everything else is copied byte for byte, so intrinsic `fill`/`stroke`
/// colours, gradients, dimensions and `preserveAspectRatio` are preserved.
pub(crate) fn recolor(markup: &str, color: Rgb) -> String {
    let hex = color.hex();
    recolor_with_token(markup, &hex)
}

/// Replaces every verified `currentColor` substitution site (including XML character references
/// and root-color injection for CSS attribute-selector conflicts) with [`vecanim_ir::BAKED_COLOR_SLOT`]
/// so runtime `emit_svg` on `BakedFrames` needs zero XML/CSS parsing.
pub(crate) fn bake_color_slots(markup: &str) -> String {
    let mut slot = [0u8; 4];
    let token = vecanim_ir::BAKED_COLOR_SLOT.encode_utf8(&mut slot);
    recolor_with_token(markup, token)
}

fn recolor_with_token(markup: &str, token: &str) -> String {
    let (resolved, skipped_cc_var) = resolve_css_var_fallbacks_with_status(markup);
    let src = resolved.as_ref();
    if !has_current_color(src) && !skipped_cc_var {
        return resolved.into_owned();
    }
    match choose_current_color_strategy(src, skipped_cc_var) {
        CurrentColorStrategy::InjectRootColorAttr(insert_pos) => {
            let mut out = String::with_capacity(src.len() + 16);
            out.push_str(&src[..insert_pos]);
            out.push_str(" color=\"");
            out.push_str(token);
            out.push('"');
            out.push_str(&src[insert_pos..]);
            return out;
        }
        CurrentColorStrategy::InjectRootStyleColor(insert_pos) => {
            let mut out = String::with_capacity(src.len() + 24);
            out.push_str(&src[..insert_pos]);
            out.push_str(" style=\"color:");
            out.push_str(token);
            out.push('"');
            out.push_str(&src[insert_pos..]);
            return out;
        }
        CurrentColorStrategy::Blocked => return resolved.into_owned(),
        CurrentColorStrategy::DirectReplace => {}
    }

    let mut out = String::with_capacity(src.len());
    let mut copied = 0;
    let mut replaced = false;

    scan_current_color_ranges(src, |start, end, emit_color| {
        if start < copied || end < start || end > src.len() {
            return;
        }
        out.push_str(&src[copied..start]);
        if emit_color {
            out.push_str(token);
        }
        copied = end;
        replaced = true;
    });

    if !replaced {
        return resolved.into_owned();
    }

    out.push_str(&src[copied..]);
    out
}

/// Replaces every ASCII case-insensitive `currentColor` paint keyword inside a
/// `data:image/svg+xml,...` URI with its percent-encoded `#rrggbb` (`%23rrggbb`),
/// skipping XML text/comments, `url(...)` references, and CSS selectors.
#[allow(dead_code)]
pub fn recolor_data_uri(uri: &str, color: Rgb) -> String {
    const PREFIX: &str = "data:image/svg+xml,";
    let Some(raw_payload) = uri.strip_prefix(PREFIX) else {
        return uri.to_owned();
    };
    let (payload, frag) = match raw_payload.find('#') {
        Some(idx) => (&raw_payload[..idx], &raw_payload[idx..]),
        None => (raw_payload, ""),
    };
    let pbytes = payload.as_bytes();
    let mut decoded_bytes: Vec<u8> = Vec::with_capacity(pbytes.len());
    let mut src_offsets: Vec<usize> = Vec::with_capacity(pbytes.len() + 1);
    let mut i = 0usize;
    while i < pbytes.len() {
        src_offsets.push(i);
        if pbytes[i] == b'%'
            && i + 2 < pbytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(pbytes[i + 1]), hex_nibble(pbytes[i + 2]))
        {
            decoded_bytes.push((hi << 4) | lo);
            i += 3;
        } else {
            decoded_bytes.push(pbytes[i]);
            i += 1;
        }
    }
    src_offsets.push(pbytes.len());
    let Ok(decoded) = std::str::from_utf8(&decoded_bytes) else {
        return uri.to_owned();
    };
    let (resolved_cow, skipped_cc_var) = resolve_css_var_fallbacks_with_status(decoded);
    if let Cow::Owned(resolved_svg) = resolved_cow
        && (has_current_color(&resolved_svg) || skipped_cc_var)
    {
        let recolored = recolor(&resolved_svg, color);
        if recolored == resolved_svg {
            return uri.to_owned();
        }
        let mut out = String::with_capacity(PREFIX.len() + recolored.len() + 16);
        out.push_str(PREFIX);
        for &b in recolored.as_bytes() {
            match b {
                b'%' | b'#' | b'<' | b'>' | b'"' | b' ' | b'\n' | b'\r' | b'\t' | 0x80..=0xFF => {
                    const HEX: &[u8; 16] = b"0123456789ABCDEF";
                    out.push('%');
                    out.push(HEX[(b >> 4) as usize] as char);
                    out.push(HEX[(b & 0x0F) as usize] as char);
                }
                _ => out.push(b as char),
            }
        }
        out.push_str(frag);
        return out;
    }
    if !has_current_color(decoded) && !skipped_cc_var {
        return uri.to_owned();
    }
    let hex = color.hex();
    match choose_current_color_strategy(decoded, skipped_cc_var) {
        CurrentColorStrategy::InjectRootColorAttr(insert_pos) => {
            let src_pos = src_offsets[insert_pos];
            let mut out = String::with_capacity(uri.len() + 24);
            out.push_str(PREFIX);
            out.push_str(&payload[..src_pos]);
            out.push_str("%20color%3D%22%23");
            out.push_str(&hex[1..]);
            out.push_str("%22");
            out.push_str(&payload[src_pos..]);
            out.push_str(frag);
            return out;
        }
        CurrentColorStrategy::InjectRootStyleColor(insert_pos) => {
            let src_pos = src_offsets[insert_pos];
            let mut out = String::with_capacity(uri.len() + 32);
            out.push_str(PREFIX);
            out.push_str(&payload[..src_pos]);
            out.push_str("%20style%3D%22color%3A%23");
            out.push_str(&hex[1..]);
            out.push_str("%22");
            out.push_str(&payload[src_pos..]);
            out.push_str(frag);
            return out;
        }
        CurrentColorStrategy::Blocked => return uri.to_owned(),
        CurrentColorStrategy::DirectReplace => {}
    }

    let mut out = String::with_capacity(uri.len() + 8);
    out.push_str(PREFIX);
    let mut copied = 0usize;
    let mut replaced = false;
    scan_current_color_ranges(decoded, |start, end, emit_color| {
        let src_start = src_offsets[start];
        let src_end = src_offsets[end];
        if src_start < copied || src_end < src_start {
            return;
        }
        out.push_str(&payload[copied..src_start]);
        if emit_color {
            out.push_str("%23");
            out.push_str(&hex[1..]);
        }
        copied = src_end;
        replaced = true;
    });
    if !replaced {
        return uri.to_owned();
    }
    out.push_str(&payload[copied..]);
    out.push_str(frag);
    out
}

#[allow(dead_code)]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Ensures the root `<svg>` element declares the standard SVG XML namespace
/// (`xmlns="http://www.w3.org/2000/svg"`), which browsers require for standalone
/// `data:image/svg+xml` documents loaded in `<img>` elements.
#[allow(dead_code)]
pub(crate) fn ensure_svg_xmlns(markup: &str) -> std::borrow::Cow<'_, str> {
    let Some((tag_start, tag_end)) = find_svg_open_tag(markup) else {
        return std::borrow::Cow::Borrowed(markup);
    };
    let tag = &markup[tag_start..tag_end];
    if find_attr_value(tag, "xmlns").is_some() {
        return std::borrow::Cow::Borrowed(markup);
    }
    let insert_at = if markup[..tag_end].ends_with("/>") {
        tag_end - 2
    } else {
        tag_end - 1
    };
    let mut out = String::with_capacity(markup.len() + 36);
    out.push_str(&markup[..insert_at]);
    out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    out.push_str(&markup[insert_at..]);
    std::borrow::Cow::Owned(out)
}

/// Ensures the root `<svg>` element has a `viewBox` attribute when numeric
/// `width` and `height` are present, so renderers scale the artwork cleanly to
/// arbitrary icon sizes instead of cropping to the top-left corner.
pub fn ensure_view_box(markup: &str) -> String {
    let Some((tag_start, tag_end)) = find_svg_open_tag(markup) else {
        return markup.to_owned();
    };
    let tag = &markup[tag_start..tag_end];
    if find_attr_value_exact(tag, "viewBox").is_some() {
        return markup.to_owned();
    }
    let Some(w_raw) = find_attr_value_exact(tag, "width") else {
        return markup.to_owned();
    };
    let Some(h_raw) = find_attr_value_exact(tag, "height") else {
        return markup.to_owned();
    };
    let mut w_decoded = decode_xml_attr_cow(w_raw);
    let mut h_decoded = decode_xml_attr_cow(h_raw);
    if let Some(style_raw) = find_attr_value_exact(tag, "style") {
        let style_decoded = decode_xml_attr_cow(style_raw);
        let mut css_w: Option<(String, bool)> = None;
        let mut css_h: Option<(String, bool)> = None;
        for decl in parse_css_decls(style_decoded.as_ref()) {
            if decl.name.eq_ignore_ascii_case("width") {
                if css_w.as_ref().is_none_or(|(_, imp)| !*imp || decl.important) {
                    css_w = Some((decl.value.trim().to_owned(), decl.important));
                }
            } else if decl.name.eq_ignore_ascii_case("height")
                && css_h.as_ref().is_none_or(|(_, imp)| !*imp || decl.important)
            {
                css_h = Some((decl.value.trim().to_owned(), decl.important));
            }
        }
        if let Some((cw, _)) = css_w {
            w_decoded = Cow::Owned(cw);
        }
        if let Some((ch, _)) = css_h {
            h_decoded = Cow::Owned(ch);
        }
    }
    let Some(w) = parse_px_dimension(&w_decoded) else {
        return markup.to_owned();
    };
    let Some(h) = parse_px_dimension(&h_decoded) else {
        return markup.to_owned();
    };
    if (markup.contains("<style") || markup.contains(":style"))
        && let Ok(doc) = roxmltree::Document::parse_with_options(
            markup,
            roxmltree::ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            },
        )
    {
        let style_texts = collect_style_texts(&doc);
        if style_texts_have_attr_selector(&style_texts, "viewBox") {
            return markup.to_owned();
        }
        let root = doc.root_element();
        let has_css_root_dim = style_texts.iter().any(|css| {
            fn check_items(css: &str, root: roxmltree::Node<'_, '_>, depth: usize) -> bool {
                if depth >= MAX_CSS_NESTING_DEPTH {
                    return false;
                }
                let mut ns_map = crate::css::CssNamespaces::default();
                for item in parse_stylesheet_items(css) {
                    match item {
                        CssSheetItem::QualifiedRule { prelude, body } => {
                            let sets_dim = parse_css_decls(body).into_iter().any(|d| {
                                d.name.eq_ignore_ascii_case("width")
                                    || d.name.eq_ignore_ascii_case("height")
                            });
                            if sets_dim
                                && crate::css::split_css_selector_list(prelude).into_iter().any(
                                    |sel| {
                                        crate::css::selector_specificity_if_matches_ns(
                                            sel,
                                            root,
                                            Some(&ns_map),
                                        )
                                        .is_some()
                                    },
                                )
                            {
                                return true;
                            }
                        }
                        CssSheetItem::AtRule {
                            name,
                            prelude,
                            block,
                        } => {
                            if let Some((prefix, uri)) =
                                crate::css::parse_namespace_rule(&name, prelude)
                            {
                                if let Some(p) = prefix {
                                    ns_map.prefixes.insert(p, uri);
                                } else {
                                    ns_map.default_ns = Some(uri);
                                }
                            } else if let Some(inner) = block
                                && crate::css::is_grouping_at_rule(&name)
                                && check_items(inner, root, depth + 1)
                            {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            check_items(css.as_ref(), root, 0)
        });
        if has_css_root_dim {
            return markup.to_owned();
        }
    }
    let insert_at = if markup[..tag_end].ends_with("/>") {
        tag_end - 2
    } else {
        tag_end - 1
    };
    let mut out = String::with_capacity(markup.len() + 28);
    out.push_str(&markup[..insert_at]);
    out.push_str(" viewBox=\"0 0 ");
    out.push_str(w);
    out.push(' ');
    out.push_str(h);
    out.push('"');
    out.push_str(&markup[insert_at..]);
    out
}

/// SVG features that require the full `resvg` raster backend on native NSH targets
/// because `nsh_core::svg`'s inline Canvas drawing omits them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SvgCapabilities {
    /// Document declares an SVG `<mask>` element.
    pub has_mask: bool,
    /// Document declares an SVG `<filter>` element.
    pub has_filter: bool,
    /// Document declares an SVG `<pattern>` paint server.
    pub has_pattern: bool,
    /// Document embeds a raster `<image>` element (for example PNG-backed emoji).
    pub has_embedded_image: bool,
    /// Document renders an SVG `<text>` element.
    pub has_text: bool,
}

impl SvgCapabilities {
    /// Returns `true` when any feature requires `resvg`-backed `image(...)` rendering
    /// on native NSH targets instead of inline Canvas vector drawing.
    pub const fn needs_raster_backend(self) -> bool {
        self.has_mask
            || self.has_filter
            || self.has_pattern
            || self.has_embedded_image
            || self.has_text
    }
}

/// Scans SVG markup for elements that native `nsh_core::svg` Canvas drawing cannot
/// render directly (`<mask>`, `<filter>`, `<pattern>`, `<image>`, `<text>`),
/// skipping XML comments and processing instructions.
pub fn analyze_svg_capabilities(markup: &str) -> SvgCapabilities {
    let mut caps = SvgCapabilities::default();
    if let Ok(doc) = crate::svg_lower::parse_xml_doc(markup) {
        for node in doc.descendants().filter(|n| n.is_element()) {
            let ns = node.tag_name().namespace();
            if ns.is_some_and(|u| u != "http://www.w3.org/2000/svg") {
                continue;
            }
            let name = node.tag_name().name();
            if name.eq_ignore_ascii_case("mask") {
                caps.has_mask = true;
            } else if name.eq_ignore_ascii_case("filter") {
                caps.has_filter = true;
            } else if name.eq_ignore_ascii_case("pattern") {
                caps.has_pattern = true;
            } else if name.eq_ignore_ascii_case("image") {
                caps.has_embedded_image = true;
            } else if name.eq_ignore_ascii_case("text") {
                caps.has_text = true;
            }
        }
        return caps;
    }
    let bytes = markup.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = markup[i..].find('<') else {
            break;
        };
        let pos = i + rel;
        let rest_str = &markup[pos..];
        if rest_str.starts_with("<!--") {
            let Some(end) = rest_str.find("-->") else {
                break;
            };
            i = pos + end + 3;
            continue;
        }
        if let Some(after_cdata) = rest_str.strip_prefix("<![CDATA[") {
            let Some(end) = after_cdata.find("]]>") else {
                break;
            };
            i = pos + 9 + end + 3;
            continue;
        }
        if rest_str.starts_with("<?") {
            let Some(end) = rest_str.find("?>") else {
                break;
            };
            i = pos + end + 2;
            continue;
        }
        let rest = &bytes[pos + 1..];
        if starts_with_svg_tag(rest, b"mask") {
            caps.has_mask = true;
        } else if starts_with_svg_tag(rest, b"filter") {
            caps.has_filter = true;
        } else if starts_with_svg_tag(rest, b"pattern") {
            caps.has_pattern = true;
        } else if starts_with_svg_tag(rest, b"image") {
            caps.has_embedded_image = true;
        } else if starts_with_svg_tag(rest, b"text") {
            caps.has_text = true;
        }
        i = pos + 1;
    }
    caps
}

/// Returns `true` when SVG markup contains elements (`<mask>`, `<filter>`, `<pattern>`,
/// `<image>`, or `<text>`) that require NSH's `resvg`-backed `image(...)` renderer on
/// native targets instead of inline Canvas vector drawing.
pub fn needs_raster_supersample(markup: &str) -> bool {
    analyze_svg_capabilities(markup).needs_raster_backend()
}

fn strip_optional_xml_prefix(rest: &[u8]) -> &[u8] {
    let mut k = 0;
    while k < rest.len() {
        let b = rest[k];
        if b == b':' && k > 0 {
            return &rest[k + 1..];
        }
        if !(!b.is_ascii() || b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
            break;
        }
        k += 1;
    }
    rest
}

fn starts_with_svg_tag(rest: &[u8], tag: &[u8]) -> bool {
    let local = strip_optional_xml_prefix(rest);
    local.len() > tag.len()
        && local[..tag.len()].eq_ignore_ascii_case(tag)
        && matches!(
            local[tag.len()],
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/'
        )
}

fn find_svg_open_tag(markup: &str) -> Option<(usize, usize)> {
    let bytes = markup.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rel = markup[i..].find('<')?;
        let pos = i + rel;
        let rest = &markup[pos..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->")?;
            i = pos + end + 3;
            continue;
        }
        if let Some(after_cdata) = rest.strip_prefix("<![CDATA[") {
            let end = after_cdata.find("]]>")?;
            i = pos + 9 + end + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest.find("?>")?;
            i = pos + end + 2;
            continue;
        }
        if rest
            .as_bytes()
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<!doctype"))
        {
            let mut cursor = pos + 9;
            let mut in_subset = false;
            let mut quote: Option<u8> = None;
            let mut found_end = None;
            while cursor < bytes.len() {
                if quote.is_none()
                    && in_subset
                    && bytes[cursor..].starts_with(b"<!--")
                {
                    let end = markup[cursor + 4..].find("-->")?;
                    cursor = cursor + 4 + end + 3;
                    continue;
                }
                let b = bytes[cursor];
                match quote {
                    Some(q) if b == q => quote = None,
                    Some(_) => {}
                    None if b == b'"' || b == b'\'' => quote = Some(b),
                    None if !in_subset && b == b'[' => in_subset = true,
                    None if in_subset && b == b']' => in_subset = false,
                    None if !in_subset && b == b'>' => {
                        found_end = Some(cursor + 1);
                        break;
                    }
                    None => {}
                }
                cursor += 1;
            }
            i = found_end?;
            continue;
        }
        if starts_with_svg_tag(&bytes[pos + 1..], b"svg") {
            let mut cursor = pos + 1;
            let mut quote: Option<u8> = None;
            while cursor < bytes.len() {
                let b = bytes[cursor];
                match quote {
                    Some(q) if b == q => quote = None,
                    Some(_) => {}
                    None if b == b'"' || b == b'\'' => quote = Some(b),
                    None if b == b'>' => return Some((pos, cursor + 1)),
                    None => {}
                }
                cursor += 1;
            }
            return None;
        }
        i = pos + 1;
    }
    None
}

fn find_attr_value<'a>(tag: &'a str, target: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut i = 1; // skip '<' and full tag name (e.g. "svg" or "s:svg")
    while i < bytes.len()
        && !bytes[i].is_ascii_whitespace()
        && bytes[i] != b'>'
        && bytes[i] != b'/'
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let slice = &tag[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            slice
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &tag[val_start..i]
        };
        if name.eq_ignore_ascii_case(target) {
            return Some(val);
        }
    }
    None
}

fn find_attr_value_exact<'a>(tag: &'a str, target: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut i = 1;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let slice = &tag[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            slice
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &tag[val_start..i]
        };
        if name == target {
            return Some(val);
        }
    }
    None
}

fn parse_px_dimension(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let num_str = if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
        trimmed[..bytes.len() - 2].trim()
    } else {
        trimmed
    };
    let val: f32 = num_str.parse().ok()?;
    if val.is_finite() && val > 0.0 {
        Some(num_str)
    } else {
        None
    }
}

/// Returns `true` when fixed-paint SVG markup renders exclusively white visible artwork
/// (for example `SVG Loaders` authored with `stroke="#fff"` / `fill="#fff"` for dark surfaces).
///
/// Inspects only rendered geometry nodes (ignoring `<defs>`, `<mask>`, `<clipPath>`, etc.),
/// honors CSS `<style>` rules, inline `style="..."` declarations, inherited paint, and SVG's
/// default black `fill` when omitted. Returns `false` for malformed markup or when any
/// visible stroke/fill resolves to a non-white or unknown paint.
pub fn is_white_only_svg(markup: &str) -> bool {
    let Ok(doc) = roxmltree::Document::parse_with_options(
        markup,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return false;
    };
    let style_texts = collect_style_texts(&doc);
    let css_rules = parse_paint_css(&style_texts);
    let mut by_id: std::collections::HashMap<&str, roxmltree::Node<'_, '_>> =
        std::collections::HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.insert(id, n);
        }
    }
    let state = PaintInherit::root_default();
    let mut check = PaintCheck::WhiteOnly { found_white: false };
    let ok = inspect_paint_node(
        doc.root_element(),
        state,
        &css_rules.rules,
        &css_rules.paint_keyframes,
        &by_id,
        &mut check,
        0,
        0,
    );
    match check {
        PaintCheck::WhiteOnly { found_white } => ok && found_white,
        PaintCheck::Monochrome(_)
        | PaintCheck::PureCurrentColor { .. }
        | PaintCheck::ClassifyCurrentColor { .. } => false,
    }
}

/// Returns `true` when every visible painted stroke and fill in `markup` uses
/// `currentColor` (at least one visible shape paints with `currentColor`, and
/// no visible shape paints with a fixed color, gradient, or implicit black).
///
/// Safe SVGs can inherit live `text_color` on native raster (`image`) and Web
/// double-buffered `image` backends via NSH's `tintColor: "currentColor"`
/// without flattening fixed chromatic details.
#[allow(dead_code)]
pub(crate) fn is_pure_current_color_svg(markup: &str) -> bool {
    let resolved = resolve_css_var_fallbacks(markup);
    if !has_current_color(&resolved) {
        return false;
    }
    inspect_pure_current_color(&resolved).is_some_and(|found_current| found_current)
}

/// Returns `true` when `markup` contains no visible fixed-color paint,
/// color-synthesizing filters, or embedded raster images (allowing frames that
/// are pure `currentColor` as well as completely transparent `opacity="0"`
/// fade-in/out frames to be safely tinted).
#[allow(dead_code)]
pub(crate) fn is_pure_or_empty_current_color_svg(markup: &str) -> bool {
    let resolved = resolve_css_var_fallbacks(markup);
    inspect_pure_current_color(&resolved).is_some()
}

#[allow(dead_code)]
fn inspect_pure_current_color(resolved: &str) -> Option<bool> {
    let doc = roxmltree::Document::parse_with_options(
        resolved,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ).ok()?;
    let style_texts = collect_style_texts(&doc);
    let css_rules = parse_paint_css(&style_texts);
    let mut by_id: std::collections::HashMap<&str, roxmltree::Node<'_, '_>> =
        std::collections::HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.insert(id, n);
        }
    }
    let state = PaintInherit::root_default();
    let mut check = PaintCheck::PureCurrentColor {
        found_current: false,
    };
    let ok = inspect_paint_node(
        doc.root_element(),
        state,
        &css_rules.rules,
        &css_rules.paint_keyframes,
        &by_id,
        &mut check,
        0,
        0,
    );
    match check {
        PaintCheck::PureCurrentColor { found_current } if ok => Some(found_current),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct StrokeWidthVal<'a> {
    raw: &'a str,
    positive: bool,
}

impl StrokeWidthVal<'static> {
    const DEFAULT: Self = Self {
        raw: "1",
        positive: true,
    };
}

#[derive(Clone, Copy)]
struct PaintInherit<'a> {
    color: Option<&'a str>,
    fill: Option<&'a str>,
    fill_is_implicit: bool,
    stroke: Option<&'a str>,
    fill_opacity: f32,
    fill_opacity_animated: bool,
    stroke_opacity: f32,
    stroke_opacity_animated: bool,
    stroke_width: StrokeWidthVal<'a>,
    stroke_width_animated: bool,
    opacity: f32,
    parent_local_opacity: f32,
    parent_local_opacity_animated: bool,
    parent_mask: Option<&'a str>,
    parent_filter: Option<&'a str>,
    parent_clip_path: Option<&'a str>,
    marker_start: Option<&'a str>,
    marker_mid: Option<&'a str>,
    marker_end: Option<&'a str>,
    visibility_hidden: bool,
    stroke_before_fill: bool,
}

impl<'a> PaintInherit<'a> {
    fn root_default() -> Self {
        Self {
            color: None,
            fill: Some("black"),
            fill_is_implicit: true,
            stroke: None,
            fill_opacity: 1.0,
            fill_opacity_animated: false,
            stroke_opacity: 1.0,
            stroke_opacity_animated: false,
            stroke_width: StrokeWidthVal::DEFAULT,
            stroke_width_animated: false,
            opacity: 1.0,
            parent_local_opacity: 1.0,
            parent_local_opacity_animated: false,
            parent_mask: None,
            parent_filter: None,
            parent_clip_path: None,
            marker_start: None,
            marker_mid: None,
            marker_end: None,
            visibility_hidden: false,
            stroke_before_fill: false,
        }
    }
}

#[derive(Default)]
struct MonochromeAnalysis {
    ink: Option<(u8, u8, u8)>,
    used_implicit_black: bool,
    /// Document-order ordinals of top-level `<mask>` elements that inherit
    /// root implicit black (so injecting `fill="currentColor"` on `<svg>`
    /// requires pinning `fill="#000"` on those masks, while leaving masks with
    /// an ancestor `fill` like `<defs fill="white">` untouched).
    implicit_black_mask_ordinals: Vec<usize>,
}

enum PaintCheck {
    WhiteOnly { found_white: bool },
    Monochrome(MonochromeAnalysis),
    PureCurrentColor { found_current: bool },
    ClassifyCurrentColor { has_cc: bool, has_fixed: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintServerCc {
    PureCurrentColor,
    Fixed,
    Mixed,
}

fn parse_paint_rgba(raw: &str) -> Option<(u8, u8, u8, u8)> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("black") {
        return Some((0, 0, 0, 255));
    }
    if s.eq_ignore_ascii_case("white") {
        return Some((255, 255, 255, 255));
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.is_ascii() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            3 | 4 => {
                let b = hex.as_bytes();
                let d = |c: u8| -> Option<u8> { Some((c as char).to_digit(16)? as u8 * 17) };
                let a = if hex.len() == 4 { d(b[3])? } else { 255 };
                Some((d(b[0])?, d(b[1])?, d(b[2])?, a))
            }
            6 | 8 => {
                let p = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                let a = if hex.len() == 8 { p(6)? } else { 255 };
                Some((p(0)?, p(2)?, p(4)?, a))
            }
            _ => None,
        };
    }
    let compact: String = s
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let parse_chan = |p: &str| -> Option<u8> {
        if let Some(pct) = p.strip_suffix('%') {
            let v: f32 = pct.parse().ok()?;
            if !v.is_finite() {
                return None;
            }
            Some(((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8)
        } else {
            p.parse::<u8>().ok()
        }
    };
    if let Some(inner) = compact.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            return Some((
                parse_chan(parts[0])?,
                parse_chan(parts[1])?,
                parse_chan(parts[2])?,
                255,
            ));
        }
    }
    if let Some(inner) = compact
        .strip_prefix("rgba(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 4 {
            let alpha = if let Some(pct) = parts[3].strip_suffix('%') {
                let v: f32 = pct.parse().ok()?;
                if !v.is_finite() {
                    return None;
                }
                ((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8
            } else {
                let v: f32 = parts[3].parse().ok()?;
                if !v.is_finite() {
                    return None;
                }
                (v.clamp(0.0, 1.0) * 255.0).round() as u8
            };
            return Some((
                parse_chan(parts[0])?,
                parse_chan(parts[1])?,
                parse_chan(parts[2])?,
                alpha,
            ));
        }
    }
    None
}

/// Parses an opaque paint color for lossless monochrome normalization.
/// Translucent paints (`alpha < 255`) are rejected so rewriting to
/// `currentColor` or 6-digit hex cannot strip alpha.
fn parse_paint_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let (r, g, b, a) = parse_paint_rgba(raw)?;
    (a == 255).then_some((r, g, b))
}

fn is_monochrome_ink_rgb((r, g, b): (u8, u8, u8)) -> bool {
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    let chroma = hi - lo;
    if chroma <= 28 {
        return true;
    }
    let lum = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
    hi <= 105 && lum <= 65.0
}

fn rgb_close(a: (u8, u8, u8), b: (u8, u8, u8)) -> bool {
    a.0.abs_diff(b.0) <= 16 && a.1.abs_diff(b.1) <= 16 && a.2.abs_diff(b.2) <= 16
}

fn inspect_gradient_monochrome<'a>(
    id: &str,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    analysis: &mut MonochromeAnalysis,
    depth: u8,
) -> bool {
    if depth > 4 {
        return false;
    }
    let Some(&node) = by_id.get(id) else {
        return false;
    };
    let tag = node.tag_name().name();
    if tag != "linearGradient" && tag != "radialGradient" {
        return false;
    }
    let mut saw_stop = false;
    for child in node
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "stop")
    {
        saw_stop = true;
        let color = resolve_stop_color(child, css_rules);
        let Some(rgb) = parse_paint_rgb(color.unwrap_or("black")) else {
            return false;
        };
        if !is_monochrome_ink_rgb(rgb) {
            return false;
        }
        match analysis.ink {
            None => analysis.ink = Some(rgb),
            Some(prev) if rgb_close(prev, rgb) => {}
            Some(_) => return false,
        }
    }
    if saw_stop {
        return true;
    }
    let Some(href) = node
        .attribute("href")
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
        .and_then(|h| h.trim().strip_prefix('#'))
    else {
        return false;
    };
    inspect_gradient_monochrome(href, css_rules, by_id, analysis, depth + 1)
}

fn paint_matches_monochrome_target(val: &str, target_rgb: (u8, u8, u8)) -> bool {
    parse_paint_rgb(val)
        .is_some_and(|rgb| is_monochrome_ink_rgb(rgb) && rgb_close(rgb, target_rgb))
}

fn node_explicit_paints_match_target(
    node: roxmltree::Node<'_, '_>,
    target_rgb: (u8, u8, u8),
) -> bool {
    for attr in ["fill", "stroke", "stop-color"] {
        if let Some(v) = node.attribute(attr)
            && paint_matches_monochrome_target(v, target_rgb)
        {
            return true;
        }
    }
    if let Some(style) = node.attribute("style") {
        let mut hit = false;
        apply_style_decls(style, |prop, val| {
            if matches!(prop, "fill" | "stroke" | "stop-color")
                && paint_matches_monochrome_target(val, target_rgb)
            {
                hit = true;
            }
        });
        if hit {
            return true;
        }
    }
    false
}

fn node_css_paints_match_target<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
    target_rgb: (u8, u8, u8),
) -> bool {
    for rule in css_rules {
        if rule_best_specificity(rule, node).is_none() {
            continue;
        }
        if rule.fill.is_some_and(|d| paint_matches_monochrome_target(d.val, target_rgb))
            || rule.stroke.is_some_and(|d| paint_matches_monochrome_target(d.val, target_rgb))
            || rule
                .stop_color
                .is_some_and(|d| paint_matches_monochrome_target(d.val, target_rgb))
        {
            return true;
        }
    }
    false
}

fn node_is_inside_mask(mut node: roxmltree::Node<'_, '_>) -> bool {
    loop {
        if node.tag_name().name() == "mask" {
            return true;
        }
        match node.parent_element() {
            Some(p) => node = p,
            None => return false,
        }
    }
}

fn paint_server_outside_mask_affected_by_rewrite<'a>(
    id: &str,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    target_rgb: (u8, u8, u8),
    depth: u8,
) -> bool {
    if depth >= 4 {
        return true;
    }
    let Some(&node) = by_id.get(id) else {
        return false;
    };
    let tag = node.tag_name().name();
    let outside_mask = !node_is_inside_mask(node);
    if matches!(tag, "linearGradient" | "radialGradient") {
        let mut saw_stop = false;
        for child in node.children().filter(|c| c.is_element() && c.tag_name().name() == "stop") {
            saw_stop = true;
            if node_css_paints_match_target(child, css_rules, target_rgb) {
                return true;
            }
            if outside_mask {
                if node_explicit_paints_match_target(child, target_rgb) {
                    return true;
                }
                if rgb_close((0, 0, 0), target_rgb) && resolve_stop_color(child, css_rules).is_none()
                {
                    return true;
                }
            }
        }
        if !saw_stop
            && let Some(href) = node
                .attribute("href")
                .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                .and_then(|h| h.trim().strip_prefix('#'))
        {
            return paint_server_outside_mask_affected_by_rewrite(
                href,
                css_rules,
                by_id,
                target_rgb,
                depth + 1,
            );
        }
        return false;
    }
    if matches!(tag, "pattern" | "marker") {
        if mask_subtree_affected_by_monochrome_rewrite(
            node,
            css_rules,
            by_id,
            target_rgb,
            outside_mask,
            depth + 1,
        ) {
            return true;
        }
        if !node.children().any(|c| c.is_element())
            && let Some(href) = node
                .attribute("href")
                .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                .and_then(|h| h.trim().strip_prefix('#'))
        {
            return paint_server_outside_mask_affected_by_rewrite(
                href,
                css_rules,
                by_id,
                target_rgb,
                depth + 1,
            );
        }
    }
    false
}

fn mask_subtree_affected_by_monochrome_rewrite<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    target_rgb: (u8, u8, u8),
    outside_mask: bool,
    depth: u8,
) -> bool {
    if depth > 8 {
        return true;
    }
    if node_css_paints_match_target(node, css_rules, target_rgb) {
        return true;
    }
    if outside_mask && node_explicit_paints_match_target(node, target_rgb) {
        return true;
    }
    let check_url = |val: &str| -> bool {
        parse_url_id(val).is_some_and(|id| {
            paint_server_outside_mask_affected_by_rewrite(id, css_rules, by_id, target_rgb, depth)
        })
    };
    for attr in ["fill", "stroke", "marker", "marker-start", "marker-mid", "marker-end"] {
        if let Some(v) = node.attribute(attr)
            && check_url(v)
        {
            return true;
        }
    }
    if let Some(style) = node.attribute("style") {
        let mut hit = false;
        apply_style_decls(style, |prop, val| {
            if matches!(
                prop,
                "fill" | "stroke" | "marker" | "marker-start" | "marker-mid" | "marker-end"
            ) && check_url(val)
            {
                hit = true;
            }
        });
        if hit {
            return true;
        }
    }
    for rule in css_rules {
        if rule_best_specificity(rule, node).is_none() {
            continue;
        }
        if rule.fill.is_some_and(|d| check_url(d.val))
            || rule.stroke.is_some_and(|d| check_url(d.val))
            || rule.marker_start.is_some_and(|d| check_url(d.val))
            || rule.marker_mid.is_some_and(|d| check_url(d.val))
            || rule.marker_end.is_some_and(|d| check_url(d.val))
        {
            return true;
        }
    }
    if node.tag_name().name() == "use"
        && let Some(href) = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
            .and_then(|h| h.trim().strip_prefix('#'))
        && let Some(&target) = by_id.get(href)
        && mask_subtree_affected_by_monochrome_rewrite(
            target,
            css_rules,
            by_id,
            target_rgb,
            !node_is_inside_mask(target),
            depth + 1,
        ) {
            return true;
        }
    node.children().filter(|c| c.is_element()).any(|child| {
        mask_subtree_affected_by_monochrome_rewrite(
            child,
            css_rules,
            by_id,
            target_rgb,
            outside_mask,
            depth,
        )
    })
}

fn monochrome_rewrite_affects_luminance_mask<'a>(
    doc: &'a roxmltree::Document<'a>,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    target_rgb: (u8, u8, u8),
) -> bool {
    for mask in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "mask")
    {
        if resolve_mask_type_is_alpha(mask, css_rules) {
            continue;
        }
        let mut anc = mask.parent_element();
        while let Some(el) = anc {
            if node_explicit_paints_match_target(el, target_rgb)
                || node_css_paints_match_target(el, css_rules, target_rgb)
            {
                return true;
            }
            anc = el.parent_element();
        }
        if mask_subtree_affected_by_monochrome_rewrite(mask, css_rules, by_id, target_rgb, false, 0)
        {
            return true;
        }
    }
    false
}

fn style_texts_have_attr_selector(
    style_texts: &[std::borrow::Cow<'_, str>],
    attr_name: &str,
) -> bool {
    style_texts
        .iter()
        .any(|raw| stylesheet_mentions_attr(raw.as_ref(), attr_name))
}

fn analyze_monochrome_svg(markup: &str) -> Option<MonochromeAnalysis> {
    let doc = roxmltree::Document::parse_with_options(
        markup,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ).ok()?;
    let style_texts = collect_style_texts(&doc);
    let css_rules = parse_paint_css(&style_texts);
    let mut by_id: std::collections::HashMap<&str, roxmltree::Node<'_, '_>> =
        std::collections::HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.insert(id, n);
        }
    }
    let state = PaintInherit::root_default();
    let mut check = PaintCheck::Monochrome(MonochromeAnalysis::default());
    let ok = inspect_paint_node(
        doc.root_element(),
        state,
        &css_rules.rules,
        &css_rules.paint_keyframes,
        &by_id,
        &mut check,
        0,
        0,
    );
    if !ok {
        return None;
    }
    match check {
        PaintCheck::Monochrome(mut analysis) => {
            let target_rgb = analysis.ink?;
            if monochrome_rewrite_affects_luminance_mask(&doc, &css_rules.rules, &by_id, target_rgb)
            {
                return None;
            }
            // Reject when a `<style>` element nested inside `<mask>`/`<clipPath>`/`<filter>`
            // (which the streaming rewriter skips) declares a monochrome target paint.
            let has_skipped_style_with_target = doc
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "style")
                .any(|s| {
                    let mut anc = s.parent_element();
                    let mut inside_skipped = false;
                    while let Some(el) = anc {
                        if matches!(el.tag_name().name(), "mask" | "clipPath" | "filter") {
                            inside_skipped = true;
                            break;
                        }
                        anc = el.parent_element();
                    }
                    if !inside_skipped {
                        return false;
                    }
                    let txt = element_text_content(s);
                    rewrite_css_paint_block(txt.as_ref(), target_rgb, true) != txt.as_ref()
                });
            if has_skipped_style_with_target {
                return None;
            }
            if analysis.used_implicit_black {
                let mut mask_ord = 0usize;
                for n in doc
                    .descendants()
                    .filter(|n| n.is_element() && n.tag_name().name() == "mask")
                {
                    let nested_in_skip = n.ancestors().skip(1).any(|a| {
                        a.is_element()
                            && matches!(a.tag_name().name(), "mask" | "clipPath" | "filter")
                    });
                    if nested_in_skip {
                        continue;
                    }
                    let anc_inh =
                        resolve_ancestor_paint_inherit(n, &css_rules.rules, &css_rules.paint_keyframes);
                    if anc_inh.fill_is_implicit {
                        analysis.implicit_black_mask_ordinals.push(mask_ord);
                    }
                    mask_ord += 1;
                }
            }
            // R33-02 / R35-10: Reject monochrome normalization whenever injecting or rewriting
            // `fill`, `stroke`, `stop-color`, or inline `style` attributes could change matching
            // of attribute selectors in `<style>` (e.g. `stop[stop-color^="#"] { stop-opacity:0 }`).
            let attr_paint_matches_target = |val: &str| {
                parse_paint_rgb(val)
                    .is_some_and(|rgb| is_monochrome_ink_rgb(rgb) && rgb_close(rgb, target_rgb))
            };
            if style_texts_have_attr_selector(&style_texts, "fill")
                && (analysis.used_implicit_black
                    || doc.descendants().any(|n| {
                        n.is_element()
                            && n.attribute("fill").is_some_and(attr_paint_matches_target)
                    }))
            {
                return None;
            }
            if style_texts_have_attr_selector(&style_texts, "stroke")
                && doc.descendants().any(|n| {
                    n.is_element()
                        && n.attribute("stroke").is_some_and(attr_paint_matches_target)
                })
            {
                return None;
            }
            if style_texts_have_attr_selector(&style_texts, "stop-color")
                && doc.descendants().any(|n| {
                    if !n.is_element() {
                        return false;
                    }
                    if n.attribute("stop-color").is_some_and(attr_paint_matches_target) {
                        return true;
                    }
                    rgb_close((0, 0, 0), target_rgb)
                        && n.tag_name().name() == "stop"
                        && n.attribute("stop-color").is_none()
                        && !n.attribute("style").is_some_and(|st| {
                            let mut has_sc = false;
                            apply_style_decls(st, |p, _| {
                                if p == "stop-color" {
                                    has_sc = true;
                                }
                            });
                            has_sc
                        })
                })
            {
                return None;
            }
            if style_texts_have_attr_selector(&style_texts, "style")
                && doc.descendants().any(|n| {
                    n.is_element()
                        && n.attribute("style")
                            .is_some_and(|st| rewrite_css_paint_block(st, target_rgb, false) != st)
                })
            {
                return None;
            }
            Some(analysis)
        }
        _ => None,
    }
}

fn rewrite_css_paint_block(
    css: &str,
    target_rgb: (u8, u8, u8),
    is_stylesheet: bool,
) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 16);
    let mut i = 0;
    let mut copied = 0;
    let mut brace_depth = 0usize;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next_len = css[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_len;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_len = css[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + next_len;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if is_stylesheet {
            if bytes[i] == b'{' {
                brace_depth += 1;
                i += 1;
                continue;
            }
            if bytes[i] == b'}' {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if brace_depth == 0 {
                i += 1;
                continue;
            }
        }
        let at_boundary = i == 0
            || matches!(
                bytes[i - 1],
                b'{' | b';' | b' ' | b'\t' | b'\n' | b'\r'
            )
            || (i >= 2 && bytes[i - 2] == b'*' && bytes[i - 1] == b'/');
        if at_boundary {
            let rest = &css[i..];
            let prop_len = ["stop-color", "stroke", "fill"].iter().find_map(|p| {
                let pl = p.len();
                if rest.len() > pl && rest.as_bytes()[..pl].eq_ignore_ascii_case(p.as_bytes()) {
                    let trimmed = trim_css_comments_and_ws(&rest[pl..]);
                    if trimmed.starts_with(':') {
                        return Some(pl);
                    }
                }
                None
            });
            if let Some(pl) = prop_len {
                let mut cursor = i + pl;
                loop {
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if cursor + 1 < bytes.len()
                        && bytes[cursor] == b'/'
                        && bytes[cursor + 1] == b'*'
                    {
                        cursor += 2;
                        while cursor + 1 < bytes.len()
                            && !(bytes[cursor] == b'*' && bytes[cursor + 1] == b'/')
                        {
                            cursor += 1;
                        }
                        cursor = (cursor + 2).min(bytes.len());
                        continue;
                    }
                    break;
                }
                if cursor < bytes.len() && bytes[cursor] == b':' {
                    cursor += 1;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    let val_start = cursor;
                    while cursor < bytes.len() && bytes[cursor] != b';' && bytes[cursor] != b'}' {
                        if cursor + 1 < bytes.len()
                            && bytes[cursor] == b'/'
                            && bytes[cursor + 1] == b'*'
                        {
                            cursor += 2;
                            while cursor + 1 < bytes.len()
                                && !(bytes[cursor] == b'*' && bytes[cursor + 1] == b'/')
                            {
                                cursor += 1;
                            }
                            cursor = (cursor + 2).min(bytes.len());
                            continue;
                        }
                        cursor += 1;
                    }
                    let raw_val = &css[val_start..cursor];
                    let (paint_part_raw, important) = split_important(raw_val);
                    let paint_part = strip_css_comments_preserve_quotes(paint_part_raw);
                    if let Some(rgb) = parse_paint_rgb(paint_part.trim())
                        && is_monochrome_ink_rgb(rgb)
                        && rgb_close(rgb, target_rgb)
                    {
                        out.push_str(&css[copied..val_start]);
                        out.push_str("currentColor");
                        if important {
                            out.push_str(" !important");
                        }
                        copied = cursor;
                        i = cursor;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out.push_str(&css[copied..]);
    out
}

fn rewrite_open_tag_paints(
    tag: &str,
    tag_name: &str,
    target_rgb: (u8, u8, u8),
    inject_root_fill: bool,
    inject_mask_black: bool,
) -> String {
    let bytes = tag.as_bytes();
    let self_closing = tag.ends_with("/>");
    let body_end = if self_closing {
        bytes.len().saturating_sub(2)
    } else {
        bytes.len().saturating_sub(1)
    };
    // Skip `<` and the full raw qualified tag name (including any ASCII or Unicode namespace prefix)
    // so attribute scanning always begins on a valid UTF-8 boundary after the element name.
    let mut i = 1usize.min(body_end);
    while i < body_end && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut out = String::with_capacity(tag.len() + 24);
    let mut copied = 0;
    let mut has_fill_attr = false;
    let mut has_stop_color = false;

    while i < body_end {
        while i < body_end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= body_end {
            break;
        }
        let name_start = i;
        while i < body_end && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let attr_name = &tag[name_start..i];
        while i < body_end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= body_end || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < body_end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= body_end {
            break;
        }
        let (val_start, val_end, next_i) = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let vs = i + 1;
            let mut cur = vs;
            while cur < body_end && bytes[cur] != q {
                cur += 1;
            }
            (vs, cur, (cur + 1).min(body_end))
        } else {
            let vs = i;
            let mut cur = vs;
            while cur < body_end && !bytes[cur].is_ascii_whitespace() {
                cur += 1;
            }
            (vs, cur, cur)
        };
        let val = &tag[val_start..val_end];
        if attr_name.eq_ignore_ascii_case("fill") {
            has_fill_attr = true;
        }
        if attr_name.eq_ignore_ascii_case("stop-color") {
            has_stop_color = true;
        }

        if inject_mask_black {
            // Do not rewrite explicit paints inside <mask> tags; only track `fill`.
            i = next_i;
            continue;
        }

        if attr_name.eq_ignore_ascii_case("fill")
            || attr_name.eq_ignore_ascii_case("stroke")
            || attr_name.eq_ignore_ascii_case("stop-color")
        {
            let decoded_val = decode_xml_attr_cow(val);
            if let Some(rgb) = parse_paint_rgb(decoded_val.as_ref())
                && is_monochrome_ink_rgb(rgb)
                && rgb_close(rgb, target_rgb)
            {
                out.push_str(&tag[copied..val_start]);
                out.push_str("currentColor");
                copied = val_end;
            }
        } else if attr_name.eq_ignore_ascii_case("style") {
            let decoded_val = decode_xml_attr_cow(val);
            apply_style_decls(decoded_val.as_ref(), |prop, _| {
                if prop == "stop-color" {
                    has_stop_color = true;
                }
            });
            let rewritten = rewrite_css_paint_block(decoded_val.as_ref(), target_rgb, false);
            if rewritten != decoded_val.as_ref() {
                out.push_str(&tag[copied..val_start]);
                let single_quoted = val_start > 0 && tag.as_bytes()[val_start - 1] == b'\'';
                if single_quoted {
                    for ch in rewritten.chars() {
                        if ch == '\'' {
                            out.push_str("&apos;");
                        } else {
                            let mut buf = [0u8; 4];
                            push_xml_escaped(&mut out, ch.encode_utf8(&mut buf), true);
                        }
                    }
                } else {
                    push_xml_escaped(&mut out, &rewritten, true);
                }
                copied = val_end;
            }
        }
        i = next_i;
    }

    out.push_str(&tag[copied..body_end]);
    if inject_root_fill && !has_fill_attr {
        out.push_str(" fill=\"currentColor\"");
    }
    if inject_mask_black && !has_fill_attr {
        out.push_str(" fill=\"#000\"");
    }
    if !inject_mask_black
        && tag_name.eq_ignore_ascii_case("stop")
        && rgb_close((0, 0, 0), target_rgb)
        && !has_stop_color
    {
        out.push_str(" stop-color=\"currentColor\"");
    }
    out.push_str(&tag[body_end..]);
    out
}

fn rewrite_monochrome_to_current_color(markup: &str, analysis: &MonochromeAnalysis) -> String {
    let target_rgb = analysis.ink.expect("monochrome ink present");
    let bytes = markup.as_bytes();
    let mut out = String::with_capacity(markup.len() + 32);
    let mut i = 0;
    let mut skip_depth = 0usize;
    let mut mask_ordinal = 0usize;
    let mut style_tag_name: Option<String> = None;
    let mut style_buf = String::new();
    let mut root_svg_seen = false;
    let mut ns_stack = SvgNsStack::new();

    while i < bytes.len() {
        let in_style = style_tag_name.is_some();
        let Some(rel) = markup[i..].find('<') else {
            let chunk = &markup[i..];
            if in_style && skip_depth == 0 {
                style_buf.push_str(&decode_xml_attr_cow(chunk));
                let rewritten = rewrite_css_paint_block(&style_buf, target_rgb, true);
                push_xml_escaped(&mut out, &rewritten, false);
                style_buf.clear();
            } else {
                out.push_str(chunk);
            }
            break;
        };
        let text_chunk = &markup[i..i + rel];
        if in_style && skip_depth == 0 {
            style_buf.push_str(&decode_xml_attr_cow(text_chunk));
        } else {
            out.push_str(text_chunk);
        }
        let pos = i + rel;

        // Pass comments, CDATA, processing instructions, and DOCTYPE through verbatim.
        // Inside `<style>`, strip XML comments while buffering so declarations split by
        // comments (e.g. `fi<!--split-->ll:#000`) are rewritten atomically.
        if markup[pos..].starts_with("<!--") {
            let end = markup[pos + 4..]
                .find("-->")
                .map_or(bytes.len(), |p| pos + 4 + p + 3);
            if !(in_style && skip_depth == 0) {
                out.push_str(&markup[pos..end]);
            }
            i = end;
            continue;
        }
        if markup[pos..].starts_with("<![CDATA[") {
            let Some(p) = markup[pos + 9..].find("]]>") else {
                out.push_str(&markup[pos..]);
                break;
            };
            let inner_end = pos + 9 + p;
            let end = inner_end + 3;
            if in_style && skip_depth == 0 {
                style_buf.push_str(&markup[pos + 9..inner_end]);
            } else {
                out.push_str(&markup[pos..end]);
            }
            i = end;
            continue;
        }
        if markup[pos..].starts_with("<?") || markup[pos..].starts_with("<!") {
            let end = markup[pos..]
                .find('>')
                .map_or(bytes.len(), |p| pos + p + 1);
            out.push_str(&markup[pos..end]);
            i = end;
            continue;
        }

        // Scan balanced tag end respecting quoted attributes.
        let mut cur = pos + 1;
        let mut quote: Option<u8> = None;
        while cur < bytes.len() {
            let b = bytes[cur];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => {
                    cur += 1;
                    break;
                }
                None => {}
            }
            cur += 1;
        }
        let tag = &markup[pos..cur];
        if !tag.ends_with('>') {
            break;
        }
        let closing = tag.starts_with("</");
        let self_closing = !closing && tag.ends_with("/>");
        let name_start = if closing { 2 } else { 1 };
        let name_end = tag[name_start..]
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .map_or(tag.len(), |p| name_start + p);
        let name = &tag[name_start..name_end];

        if closing {
            let svg_local = ns_stack.svg_local_name(name);
            let is_skip_container = svg_local.is_some_and(|local| {
                local.eq_ignore_ascii_case("mask")
                    || local.eq_ignore_ascii_case("clipPath")
                    || local.eq_ignore_ascii_case("filter")
            });
            if style_tag_name.as_deref() == Some(name) {
                if skip_depth == 0 {
                    let rewritten = rewrite_css_paint_block(&style_buf, target_rgb, true);
                    push_xml_escaped(&mut out, &rewritten, false);
                    style_buf.clear();
                }
                style_tag_name = None;
            }
            if is_skip_container {
                skip_depth = skip_depth.saturating_sub(1);
            }
            ns_stack.pop(name);
            out.push_str(tag);
            i = cur;
            continue;
        }

        let body_end = if self_closing {
            tag.len().saturating_sub(2)
        } else {
            tag.len().saturating_sub(1)
        };
        let xmlns_attrs = collect_tag_xmlns_attrs(tag, name_end, body_end);
        if !self_closing {
            ns_stack.push(name, &xmlns_attrs);
        }
        let svg_local = if self_closing {
            let mut local = ns_stack.svg_local_name(name);
            if !xmlns_attrs.is_empty() {
                ns_stack.push(name, &xmlns_attrs);
                local = ns_stack.svg_local_name(name);
                ns_stack.pop(name);
            }
            local
        } else {
            ns_stack.svg_local_name(name)
        };
        let is_skip_container = svg_local.is_some_and(|local| {
            local.eq_ignore_ascii_case("mask")
                || local.eq_ignore_ascii_case("clipPath")
                || local.eq_ignore_ascii_case("filter")
        });

        if is_skip_container {
            let is_top_mask =
                skip_depth == 0 && svg_local.is_some_and(|local| local.eq_ignore_ascii_case("mask"));
            let inject_mask_black = is_top_mask
                && analysis.used_implicit_black
                && analysis.implicit_black_mask_ordinals.contains(&mask_ordinal);
            if is_top_mask {
                mask_ordinal += 1;
            }
            if inject_mask_black {
                out.push_str(&rewrite_open_tag_paints(
                    tag,
                    svg_local.unwrap_or(name),
                    target_rgb,
                    false,
                    true,
                ));
            } else {
                out.push_str(tag);
            }
            if !self_closing {
                skip_depth += 1;
            }
            i = cur;
            continue;
        }

        if skip_depth > 0 {
            out.push_str(tag);
            i = cur;
            continue;
        }

        if !self_closing && style_tag_name.is_none() && ns_stack.is_svg_style_tag(name) {
            style_tag_name = Some(name.to_owned());
            style_buf.clear();
            out.push_str(tag);
            i = cur;
            continue;
        }

        let is_root_svg =
            !root_svg_seen && svg_local.is_some_and(|local| local.eq_ignore_ascii_case("svg"));
        if is_root_svg {
            root_svg_seen = true;
        }
        out.push_str(&rewrite_open_tag_paints(
            tag,
            svg_local.unwrap_or(name),
            target_rgb,
            is_root_svg && analysis.used_implicit_black,
            false,
        ));
        i = cur;
    }
    out
}

/// Converts a single-ink monochrome SVG (implicit black fill or hardcoded
/// monochrome/dark-ink fill/stroke) to use `currentColor`, so light/dark theme
/// inheritance and color tinting work uniformly across monochrome icon sets.
///
/// Returns `Some(markup)` when the SVG already uses `currentColor` (after
/// resolving `var(--..., fallback)`) or was normalized from a single monochrome
/// ink. Returns `None` for multi-color, chromatic, or raster-image artwork so
/// brand and emoji sets keep their authored palette untouched.
pub fn normalize_monochrome(markup: &str) -> Option<String> {
    let resolved = resolve_css_var_fallbacks(markup);
    if has_current_color(&resolved) {
        return Some(resolved.into_owned());
    }
    let analysis = analyze_monochrome_svg(&resolved)?;
    Some(rewrite_monochrome_to_current_color(&resolved, &analysis))
}

/// Returns `true` when SVG markup accepts color tinting — either via an explicit
/// `currentColor` input or by normalizing a single-ink monochrome SVG.
pub fn supports_color_adaptive(markup: &str) -> bool {
    let (resolved, skipped_cc_var) = resolve_css_var_fallbacks_with_status(markup);
    if has_current_color(&resolved) || skipped_cc_var {
        return !matches!(
            choose_current_color_strategy(&resolved, skipped_cc_var),
            CurrentColorStrategy::Blocked
        );
    }
    analyze_monochrome_svg(&resolved).is_some()
}

/// Recolors an SVG with `color`: replaces `currentColor` when present, or
/// normalizes a single-ink monochrome SVG to `color` while preserving
/// multi-color and chromatic artwork unchanged.
pub fn recolor_adaptive(markup: &str, color: Rgb) -> String {
    let (resolved, skipped_cc_var) = resolve_css_var_fallbacks_with_status(markup);
    if has_current_color(&resolved) || skipped_cc_var {
        return recolor(&resolved, color);
    }
    match analyze_monochrome_svg(&resolved) {
        Some(analysis) => {
            let normalized = rewrite_monochrome_to_current_color(&resolved, &analysis);
            recolor(&normalized, color)
        }
        None => resolved.into_owned(),
    }
}

#[derive(Clone, Copy, Default)]
struct PaintAnim {
    opacity: bool,
    fill_opacity: bool,
    stroke_opacity: bool,
    stroke_width: bool,
    fixed_paint: bool,
}

impl PaintAnim {
    fn any(self) -> bool {
        self.opacity
            || self.fill_opacity
            || self.stroke_opacity
            || self.stroke_width
            || self.fixed_paint
    }

    fn merge(&mut self, other: Self) {
        self.opacity |= other.opacity;
        self.fill_opacity |= other.fill_opacity;
        self.stroke_opacity |= other.stroke_opacity;
        self.stroke_width |= other.stroke_width;
        self.fixed_paint |= other.fixed_paint;
    }
}

fn is_fixed_paint_anim_token(val: &str, is_color_prop: bool) -> bool {
    let t = val.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("inherit") || t.eq_ignore_ascii_case("currentcolor") {
        return false;
    }
    if !is_color_prop && (t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("transparent")) {
        return false;
    }
    true
}

#[derive(Clone, Copy)]
enum InheritOr<T> {
    Inherit,
    Value(T),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CascadePriority {
    important: bool,
    /// `0` = XML presentation attribute, `1` = `<style>` rule, `2` = inline `style="..."`.
    origin: u8,
    ids: u16,
    classes: u16,
    tags: u16,
    order: usize,
}

impl CascadePriority {
    const PRESENTATION: Self = Self {
        important: false,
        origin: 0,
        ids: 0,
        classes: 0,
        tags: 0,
        order: 0,
    };

    fn css(important: bool, spec: (u16, u16, u16), order: usize) -> Self {
        Self {
            important,
            origin: 1,
            ids: spec.0,
            classes: spec.1,
            tags: spec.2,
            order,
        }
    }

    fn inline(important: bool, order: usize) -> Self {
        Self {
            important,
            origin: 2,
            ids: 0,
            classes: 0,
            tags: 0,
            order,
        }
    }
}

#[derive(Clone, Copy)]
struct CssVal<T> {
    val: T,
    important: bool,
}

fn set_rule_decl<T>(slot: &mut Option<CssVal<T>>, val: T, important: bool) {
    if slot.as_ref().is_none_or(|cur| important || !cur.important) {
        *slot = Some(CssVal { val, important });
    }
}

struct PaintCssRule<'a> {
    selectors: Vec<&'a str>,
    namespaces: Option<CssNamespaces>,
    color: Option<CssVal<&'a str>>,
    fill: Option<CssVal<&'a str>>,
    stroke: Option<CssVal<&'a str>>,
    stop_color: Option<CssVal<&'a str>>,
    flood_color: Option<CssVal<&'a str>>,
    fill_opacity: Option<CssVal<InheritOr<f32>>>,
    stroke_opacity: Option<CssVal<InheritOr<f32>>>,
    stroke_width: Option<CssVal<InheritOr<StrokeWidthVal<'a>>>>,
    opacity: Option<CssVal<InheritOr<f32>>>,
    display_none: Option<CssVal<bool>>,
    visibility_hidden: Option<CssVal<InheritOr<bool>>>,
    paint_order_stroke_first: Option<CssVal<InheritOr<bool>>>,
    mask: Option<CssVal<&'a str>>,
    mask_type_alpha: Option<CssVal<bool>>,
    filter: Option<CssVal<&'a str>>,
    clip_path: Option<CssVal<&'a str>>,
    marker_start: Option<CssVal<&'a str>>,
    marker_mid: Option<CssVal<&'a str>>,
    marker_end: Option<CssVal<&'a str>>,
    animation_tokens: Vec<String>,
    animates_paint: PaintAnim,
}

struct ParsedPaintCss<'a> {
    rules: Vec<PaintCssRule<'a>>,
    paint_keyframes: std::collections::HashMap<String, PaintAnim>,
    has_important_paint: bool,
    has_positional_selector: bool,
    has_unsupported_compositing_selector: bool,
}

fn keyframes_body_paint_anim(body: &str) -> PaintAnim {
    let mut out = PaintAnim::default();
    for item in parse_stylesheet_items(body) {
        if let CssSheetItem::QualifiedRule { body: decl_body, .. } = item {
            apply_style_decls(decl_body, |prop, val| match prop {
                "opacity" => out.opacity = true,
                "fill-opacity" => out.fill_opacity = true,
                "stroke-opacity" => out.stroke_opacity = true,
                "stroke-width" => out.stroke_width = true,
                "fill" | "stroke" | "stop-color" => {
                    if is_fixed_paint_anim_token(val, false) {
                        out.fixed_paint = true;
                    }
                }
                "color"
                    if is_fixed_paint_anim_token(val, true) => {
                        out.fixed_paint = true;
                    }
                _ => {}
            });
        }
    }
    out
}

fn collect_animation_tokens(val: &str, out: &mut Vec<String>) {
    for tok in tokenize_css_shorthand(val) {
        match tok {
            CssShorthandToken::Ident(s)
                if !s.is_empty() && !s.eq_ignore_ascii_case("none") =>
            {
                out.push(s);
            }
            CssShorthandToken::QuotedString(s) if !s.is_empty() => {
                out.push(s);
            }
            _ => {}
        }
    }
}

pub(crate) fn element_text_content<'a>(
    node: roxmltree::Node<'a, 'a>,
) -> std::borrow::Cow<'a, str> {
    let mut iter = node
        .children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text());
    let Some(first) = iter.next() else {
        return std::borrow::Cow::Borrowed("");
    };
    let Some(second) = iter.next() else {
        return std::borrow::Cow::Borrowed(first);
    };
    let mut out = String::with_capacity(first.len() + second.len());
    out.push_str(first);
    out.push_str(second);
    for chunk in iter {
        out.push_str(chunk);
    }
    std::borrow::Cow::Owned(out)
}

fn collect_style_texts<'a>(doc: &'a roxmltree::Document<'a>) -> Vec<std::borrow::Cow<'a, str>> {
    doc.descendants()
        .filter(|n| {
            if !n.is_element() || n.tag_name().name() != "style" {
                return false;
            }
            let media = n.attribute("media").map(str::trim).unwrap_or("");
            !(media.eq_ignore_ascii_case("print")
                || media.eq_ignore_ascii_case("speech")
                || media.eq_ignore_ascii_case("not all"))
        })
        .map(element_text_content)
        .filter(|t| !t.is_empty())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn parse_paint_css_items<'a>(
    css: &'a str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    rules: &mut Vec<PaintCssRule<'a>>,
    paint_keyframes: &mut std::collections::HashMap<String, PaintAnim>,
    has_important_paint: &mut bool,
    has_positional_selector: &mut bool,
    has_unsupported_compositing_selector: &mut bool,
    depth: usize,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        let (sel_raw, body) = match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if !seen_non_ns {
                    if let Some((prefix, uri)) = parse_namespace_rule(&name, prelude) {
                        match prefix {
                            Some(p) => {
                                namespaces.prefixes.insert(p, uri);
                            }
                            None => {
                                namespaces.default_ns = Some(uri);
                            }
                        }
                        continue;
                    }
                    if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
                continue;
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(at_body),
            } => {
                seen_non_ns = true;
                if let Some(kf_name) = keyframes_rule_name(&name, prelude) {
                    let anim = keyframes_body_paint_anim(at_body);
                    if anim.any() {
                        paint_keyframes.entry(kf_name).or_default().merge(anim);
                    }
                } else if name.eq_ignore_ascii_case("media")
                    && is_unconditional_media_prelude(prelude)
                {
                    parse_paint_css_items(
                        at_body,
                        false,
                        namespaces,
                        rules,
                        paint_keyframes,
                        has_important_paint,
                        has_positional_selector,
                        has_unsupported_compositing_selector,
                        depth + 1,
                    );
                }
                continue;
            }
            CssSheetItem::QualifiedRule { prelude, body } => {
                seen_non_ns = true;
                (prelude, body)
            }
        };
        let ns_snapshot = (!namespaces.is_empty()).then(|| namespaces.clone());
        let selectors: Vec<&'a str> = split_css_selector_list(sel_raw);
        if selectors
            .iter()
            .any(|s| selector_is_positional_ns(s, ns_snapshot.as_ref()))
        {
            *has_positional_selector = true;
        }
        if selectors
            .iter()
            .any(|s| selector_mentions_attr_ns(s, "style", ns_snapshot.as_ref()))
        {
            *has_unsupported_compositing_selector = true;
        }
        let mut rule = PaintCssRule {
            selectors,
            namespaces: ns_snapshot,
            color: None,
            fill: None,
            stroke: None,
            stop_color: None,
            flood_color: None,
            fill_opacity: None,
            stroke_opacity: None,
            stroke_width: None,
            opacity: None,
            display_none: None,
            visibility_hidden: None,
            paint_order_stroke_first: None,
            mask: None,
            mask_type_alpha: None,
            filter: None,
            clip_path: None,
            marker_start: None,
            marker_mid: None,
            marker_end: None,
            animation_tokens: Vec::new(),
            animates_paint: PaintAnim::default(),
        };
        apply_style_decls_with_important(body, |prop, val, important| {
            if important && is_baked_style_prop(prop) {
                *has_important_paint = true;
            }
            match prop {
                "color" => set_rule_decl(&mut rule.color, val, important),
                "fill" => set_rule_decl(&mut rule.fill, val, important),
                "stroke" => set_rule_decl(&mut rule.stroke, val, important),
                "stop-color" => set_rule_decl(&mut rule.stop_color, val, important),
                "flood-color" => {
                    if is_valid_css_color_decl(val) {
                        set_rule_decl(&mut rule.flood_color, val, important);
                    }
                }
                "fill-opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, true) {
                        set_rule_decl(&mut rule.fill_opacity, d, important);
                    }
                }
                "stroke-opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, true) {
                        set_rule_decl(&mut rule.stroke_opacity, d, important);
                    }
                }
                "stroke-width" => {
                    if let Some(d) = parse_stroke_width_decl(val) {
                        set_rule_decl(&mut rule.stroke_width, d, important);
                    }
                }
                "opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, false) {
                        set_rule_decl(&mut rule.opacity, d, important);
                    }
                }
                "display" => {
                    set_rule_decl(
                        &mut rule.display_none,
                        val.eq_ignore_ascii_case("none"),
                        important,
                    );
                }
                "visibility" => {
                    if let Some(d) = parse_visibility_decl(val) {
                        set_rule_decl(&mut rule.visibility_hidden, d, important);
                    }
                }
                "paint-order" => {
                    if let Some(d) = parse_paint_order_decl(val) {
                        set_rule_decl(&mut rule.paint_order_stroke_first, d, important);
                    }
                }
                "mask" => set_rule_decl(&mut rule.mask, val, important),
                "mask-type" => {
                    if val.eq_ignore_ascii_case("alpha") {
                        set_rule_decl(&mut rule.mask_type_alpha, true, important);
                    } else if val.eq_ignore_ascii_case("luminance") {
                        set_rule_decl(&mut rule.mask_type_alpha, false, important);
                    }
                }
                "filter" => set_rule_decl(&mut rule.filter, val, important),
                "clip-path" => set_rule_decl(&mut rule.clip_path, val, important),
                "marker" => {
                    set_rule_decl(&mut rule.marker_start, val, important);
                    set_rule_decl(&mut rule.marker_mid, val, important);
                    set_rule_decl(&mut rule.marker_end, val, important);
                }
                "marker-start" => set_rule_decl(&mut rule.marker_start, val, important),
                "marker-mid" => set_rule_decl(&mut rule.marker_mid, val, important),
                "marker-end" => set_rule_decl(&mut rule.marker_end, val, important),
                "animation" | "animation-name" => {
                    collect_animation_tokens(val, &mut rule.animation_tokens);
                }
                _ => {}
            }
        });
        if (rule.mask.is_some()
            || rule.filter.is_some()
            || rule.clip_path.is_some()
            || rule.opacity.is_some()
            || rule.marker_start.is_some()
            || rule.marker_mid.is_some()
            || rule.marker_end.is_some())
            && rule
                .selectors
                .iter()
                .any(|s| selector_has_unsupported_syntax_ns(s, rule.namespaces.as_ref()))
        {
            *has_unsupported_compositing_selector = true;
        }
        if !rule.selectors.is_empty() {
            rules.push(rule);
        }
    }
}

fn parse_paint_css<'a>(style_texts: &'a [std::borrow::Cow<'_, str>]) -> ParsedPaintCss<'a> {
    let mut rules = Vec::new();
    let mut paint_keyframes: std::collections::HashMap<String, PaintAnim> =
        std::collections::HashMap::new();
    let mut has_important_paint = false;
    let mut has_positional_selector = false;
    let mut has_unsupported_compositing_selector = false;
    for text in style_texts {
        let mut namespaces = CssNamespaces::default();
        parse_paint_css_items(
            text.as_ref(),
            true,
            &mut namespaces,
            &mut rules,
            &mut paint_keyframes,
            &mut has_important_paint,
            &mut has_positional_selector,
            &mut has_unsupported_compositing_selector,
            0,
        );
    }
    for rule in &mut rules {
        for tok in &rule.animation_tokens {
            if let Some(&anim) = paint_keyframes.get(tok.as_str()) {
                rule.animates_paint.merge(anim);
            }
        }
    }
    ParsedPaintCss {
        rules,
        paint_keyframes,
        has_important_paint,
        has_positional_selector,
        has_unsupported_compositing_selector,
    }
}

pub(crate) struct DashCssRule {
    selectors: Vec<String>,
    namespaces: Option<CssNamespaces>,
    dasharray: Option<CssVal<String>>,
    dashoffset: Option<CssVal<String>>,
}

pub(crate) fn has_any_important_dash(rules: &[DashCssRule]) -> bool {
    rules.iter().any(|r| {
        r.dasharray.as_ref().is_some_and(|d| d.important)
            || r.dashoffset.as_ref().is_some_and(|d| d.important)
    })
}

pub(crate) struct PathLengthCssRule {
    selectors: Vec<String>,
    namespaces: Option<CssNamespaces>,
    decls: Vec<(String, String, bool)>,
}

pub(crate) struct PathLengthAttrCss {
    pub rules: Vec<PathLengthCssRule>,
    pub has_path_length_selector: bool,
    pub has_unsafe_path_length_selector: bool,
    pub has_dash_attr_selector: bool,
    pub has_style_attr_selector: bool,
}

#[allow(clippy::too_many_arguments)]
fn parse_path_length_css_items(
    css: &str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    rules: &mut Vec<PathLengthCssRule>,
    has_path_length_selector: &mut bool,
    has_unsafe_path_length_selector: &mut bool,
    has_dash_attr_selector: &mut bool,
    has_style_attr_selector: &mut bool,
    depth: usize,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        let (sel_raw, body) = match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if !seen_non_ns {
                    if let Some((prefix, uri)) = parse_namespace_rule(&name, prelude) {
                        match prefix {
                            Some(p) => {
                                namespaces.prefixes.insert(p, uri);
                            }
                            None => {
                                namespaces.default_ns = Some(uri);
                            }
                        }
                        continue;
                    }
                    if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
                continue;
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(at_body),
            } => {
                seen_non_ns = true;
                if name.eq_ignore_ascii_case("media") && is_unconditional_media_prelude(prelude) {
                    parse_path_length_css_items(
                        at_body,
                        false,
                        namespaces,
                        rules,
                        has_path_length_selector,
                        has_unsafe_path_length_selector,
                        has_dash_attr_selector,
                        has_style_attr_selector,
                        depth + 1,
                    );
                }
                continue;
            }
            CssSheetItem::QualifiedRule { prelude, body } => {
                seen_non_ns = true;
                (prelude, body)
            }
        };
        let ns_snapshot = (!namespaces.is_empty()).then(|| namespaces.clone());
        let selectors: Vec<String> = split_css_selector_list(sel_raw)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mentions_path_length = selectors
            .iter()
            .any(|s| selector_mentions_attr_ns(s, "pathLength", ns_snapshot.as_ref()));
        if mentions_path_length {
            *has_path_length_selector = true;
            if selectors.iter().any(|s| {
                selector_has_unsafe_attr_context_ns(s, "pathLength", ns_snapshot.as_ref())
            }) {
                *has_unsafe_path_length_selector = true;
            }
        }
        if selectors.iter().any(|s| {
            selector_mentions_attr_ns(s, "stroke-dasharray", ns_snapshot.as_ref())
                || selector_mentions_attr_ns(s, "stroke-dashoffset", ns_snapshot.as_ref())
        }) {
            *has_dash_attr_selector = true;
        }
        if selectors
            .iter()
            .any(|s| selector_mentions_attr_ns(s, "style", ns_snapshot.as_ref()))
        {
            *has_style_attr_selector = true;
        }
        let mut decls: Vec<(String, String, bool)> = Vec::new();
        apply_style_decls_with_important(body, |prop, val, important| {
            if !prop.eq_ignore_ascii_case("animation") && !prop.starts_with("animation-") {
                decls.push((prop.to_owned(), val.to_owned(), important));
            }
        });
        if !selectors.is_empty() && !decls.is_empty() {
            rules.push(PathLengthCssRule {
                selectors,
                namespaces: ns_snapshot,
                decls,
            });
        }
    }
}

/// Parses `<style>` rules only when a stylesheet mentions attribute selectors
/// (`[pathLength]`, `[stroke-dasharray]`, `[stroke-dashoffset]`, `[style]`)
/// that could be affected by `pathLength` dash rewriting.
pub(crate) fn parse_path_length_attr_css(
    doc: &roxmltree::Document<'_>,
) -> Option<PathLengthAttrCss> {
    let style_texts = collect_style_texts(doc);
    let any_style_has_bracket = style_texts.iter().any(|t| t.contains('['));
    if !any_style_has_bracket {
        return None;
    }
    let mut rules = Vec::new();
    let mut has_path_length_selector = false;
    let mut has_unsafe_path_length_selector = false;
    let mut has_dash_attr_selector = false;
    let mut has_style_attr_selector = false;

    for text in &style_texts {
        let mut namespaces = CssNamespaces::default();
        parse_path_length_css_items(
            text.as_ref(),
            true,
            &mut namespaces,
            &mut rules,
            &mut has_path_length_selector,
            &mut has_unsafe_path_length_selector,
            &mut has_dash_attr_selector,
            &mut has_style_attr_selector,
            0,
        );
    }

    if has_path_length_selector || has_dash_attr_selector || has_style_attr_selector {
        Some(PathLengthAttrCss {
            rules,
            has_path_length_selector,
            has_unsafe_path_length_selector,
            has_dash_attr_selector,
            has_style_attr_selector,
        })
    } else {
        None
    }
}

/// Resolves non-dash CSS declarations on `el` whose winning `<style>` rule matched
/// via a subject-only `[pathLength...]` selector, so stripping `pathLength` never
/// drops styles such as `path[pathLength] { stroke: red; }`.
pub(crate) fn resolve_path_length_dependent_styles(
    el: roxmltree::Node<'_, '_>,
    css: &PathLengthAttrCss,
) -> Vec<(String, String, bool)> {
    if !css.has_path_length_selector || el.attribute("pathLength").is_none() {
        return Vec::new();
    }
    let collect_winners = |without_pl: bool| -> Vec<(&str, &str, bool, CascadePriority)> {
        let mut winners: Vec<(&str, &str, bool, CascadePriority)> = Vec::new();
        for (rule_idx, rule) in css.rules.iter().enumerate() {
            let mut best: Option<(u16, u16, u16)> = None;
            for sel in &rule.selectors {
                let spec = if without_pl {
                    selector_specificity_if_matches_without_path_length_ns(
                        sel,
                        el,
                        rule.namespaces.as_ref(),
                    )
                } else {
                    selector_specificity_if_matches_ns(sel, el, rule.namespaces.as_ref())
                };
                if let Some(s) = spec
                    && best.is_none_or(|b| s > b)
                {
                    best = Some(s);
                }
            }
            let Some(spec) = best else {
                continue;
            };
            for (prop, val, important) in &rule.decls {
                let prop_str = prop.as_str();
                let val_str = val.as_str();
                let prio = CascadePriority::css(*important, spec, rule_idx);
                if let Some(entry) = winners.iter_mut().find(|(p, _, _, _)| *p == prop_str) {
                    if prio >= entry.3 {
                        *entry = (prop_str, val_str, *important, prio);
                    }
                } else {
                    winners.push((prop_str, val_str, *important, prio));
                }
            }
        }
        winners
    };

    let before = collect_winners(false);
    let after = collect_winners(true);
    let mut out: Vec<(String, String, bool)> = Vec::new();

    for &(prop, b_val, b_imp, _) in &before {
        match after.iter().find(|(p, _, _, _)| *p == prop) {
            None => out.push((prop.to_owned(), b_val.to_owned(), b_imp)),
            Some(&(_, a_val, a_imp, _)) if a_val.trim() != b_val.trim() => {
                out.push((prop.to_owned(), b_val.to_owned(), b_imp || a_imp));
            }
            Some(_) => {}
        }
    }
    out
}

fn parse_dash_css_items(
    css: &str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    rules: &mut Vec<DashCssRule>,
    depth: usize,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        let (sel_raw, body) = match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if !seen_non_ns {
                    if let Some((prefix, uri)) = parse_namespace_rule(&name, prelude) {
                        match prefix {
                            Some(p) => {
                                namespaces.prefixes.insert(p, uri);
                            }
                            None => {
                                namespaces.default_ns = Some(uri);
                            }
                        }
                        continue;
                    }
                    if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
                continue;
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(at_body),
            } => {
                seen_non_ns = true;
                if name.eq_ignore_ascii_case("media") && is_unconditional_media_prelude(prelude) {
                    parse_dash_css_items(at_body, false, namespaces, rules, depth + 1);
                }
                continue;
            }
            CssSheetItem::QualifiedRule { prelude, body } => {
                seen_non_ns = true;
                (prelude, body)
            }
        };
        let selectors: Vec<String> = split_css_selector_list(sel_raw)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut dasharray: Option<CssVal<String>> = None;
        let mut dashoffset: Option<CssVal<String>> = None;
        apply_style_decls_with_important(body, |prop, val, important| match prop {
            "stroke-dasharray" => set_rule_decl(&mut dasharray, val.to_owned(), important),
            "stroke-dashoffset" => set_rule_decl(&mut dashoffset, val.to_owned(), important),
            _ => {}
        });
        if !selectors.is_empty() && (dasharray.is_some() || dashoffset.is_some()) {
            rules.push(DashCssRule {
                selectors,
                namespaces: (!namespaces.is_empty()).then(|| namespaces.clone()),
                dasharray,
                dashoffset,
            });
        }
    }
}

pub(crate) fn parse_dash_css_rules(doc: &roxmltree::Document<'_>) -> Vec<DashCssRule> {
    let mut rules = Vec::new();
    for text in collect_style_texts(doc) {
        let mut namespaces = CssNamespaces::default();
        parse_dash_css_items(text.as_ref(), true, &mut namespaces, &mut rules, 0);
    }
    rules
}

pub(crate) struct ResolvedNodeDash<'a> {
    /// `(value, is_local_attr_or_inline)` — `false` when the winning dash value
    /// came from an ancestor or `<style>` rule (or explicit `inherit`), so
    /// `pathLength` resolution must inject the scaled value on `node`.
    pub dasharray: Option<(&'a str, bool)>,
    pub dashoffset: Option<(&'a str, bool)>,
    /// `true` when any matching `<style>` rule on `node` declared `!important`
    /// on `stroke-dasharray` or `stroke-dashoffset`.
    pub has_css_important: bool,
}

pub(crate) struct LocalNodeDash<'a> {
    /// `(value, from_local_attr_or_inline)` — `None` when `node` does not declare the prop.
    pub dasharray: Option<(&'a str, bool)>,
    pub dashoffset: Option<(&'a str, bool)>,
    /// `true` when the winning local declaration for `stroke-dasharray` / `stroke-dashoffset`
    /// is marked `!important` (whether from `<style>` or inline `style`).
    pub da_important: bool,
    pub do_important: bool,
    pub has_css_important: bool,
}

pub(crate) fn resolve_node_local_dash_props<'a>(
    el: roxmltree::Node<'a, 'a>,
    css_rules: &'a [DashCssRule],
) -> LocalNodeDash<'a> {
    let mut da_decl: Option<(&'a str, bool, bool, CascadePriority)> = None;
    let mut do_decl: Option<(&'a str, bool, bool, CascadePriority)> = None;
    let mut has_css_important = false;

    fn assign_dash<'a>(
        slot: &mut Option<(&'a str, bool, bool, CascadePriority)>,
        val: &'a str,
        from_local: bool,
        important: bool,
        prio: CascadePriority,
    ) {
        if slot.as_ref().is_none_or(|(_, _, _, cur)| prio >= *cur) {
            *slot = Some((val, from_local, important, prio));
        }
    }

    if let Some(v) = el.attribute("stroke-dasharray") {
        assign_dash(
            &mut da_decl,
            v.trim(),
            true,
            false,
            CascadePriority::PRESENTATION,
        );
    }
    if let Some(v) = el.attribute("stroke-dashoffset") {
        assign_dash(
            &mut do_decl,
            v.trim(),
            true,
            false,
            CascadePriority::PRESENTATION,
        );
    }
    for (rule_idx, rule) in css_rules.iter().enumerate() {
        let mut best: Option<(u16, u16, u16)> = None;
        for sel in &rule.selectors {
            if let Some(spec) =
                selector_specificity_if_matches_ns(sel, el, rule.namespaces.as_ref())
                && best.is_none_or(|b| spec > b)
            {
                best = Some(spec);
            }
        }
        let Some(spec) = best else {
            continue;
        };
        if let Some(d) = rule.dasharray.as_ref() {
            if d.important {
                has_css_important = true;
            }
            assign_dash(
                &mut da_decl,
                d.val.as_str(),
                false,
                d.important,
                CascadePriority::css(d.important, spec, rule_idx),
            );
        }
        if let Some(d) = rule.dashoffset.as_ref() {
            if d.important {
                has_css_important = true;
            }
            assign_dash(
                &mut do_decl,
                d.val.as_str(),
                false,
                d.important,
                CascadePriority::css(d.important, spec, rule_idx),
            );
        }
    }
    if let Some(style) = el.attribute("style") {
        let mut decl_idx = 0usize;
        apply_style_decls_with_important(style, |prop, val, important| {
            decl_idx += 1;
            let prio = CascadePriority::inline(important, decl_idx);
            match prop {
                "stroke-dasharray" => assign_dash(&mut da_decl, val, true, important, prio),
                "stroke-dashoffset" => assign_dash(&mut do_decl, val, true, important, prio),
                _ => {}
            }
        });
    }

    LocalNodeDash {
        dasharray: da_decl.map(|(v, l, _, _)| (v, l)),
        dashoffset: do_decl.map(|(v, l, _, _)| (v, l)),
        da_important: da_decl.is_some_and(|(_, _, imp, _)| imp),
        do_important: do_decl.is_some_and(|(_, _, imp, _)| imp),
        has_css_important,
    }
}

pub(crate) fn resolve_node_dash_props<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &'a [DashCssRule],
) -> ResolvedNodeDash<'a> {
    let mut chain = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n.is_element() {
            chain.push(n);
        }
        cur = n.parent_element();
    }
    chain.reverse();

    let mut eff_da: Option<(&'a str, bool)> = None;
    let mut eff_do: Option<(&'a str, bool)> = None;
    let mut target_css_important = false;

    for (idx, &el) in chain.iter().enumerate() {
        let is_target = idx + 1 == chain.len();
        let local = resolve_node_local_dash_props(el, css_rules);
        if is_target {
            target_css_important = local.has_css_important;
        }
        if let Some((v, from_local)) = local.dasharray {
            if v.eq_ignore_ascii_case("inherit") {
                eff_da = Some((eff_da.map_or("none", |(prev, _)| prev), false));
            } else {
                eff_da = Some((v, is_target && from_local));
            }
        } else if let Some((prev, _)) = eff_da {
            eff_da = Some((prev, false));
        }

        if let Some((v, from_local)) = local.dashoffset {
            if v.eq_ignore_ascii_case("inherit") {
                eff_do = Some((eff_do.map_or("0", |(prev, _)| prev), false));
            } else {
                eff_do = Some((v, is_target && from_local));
            }
        } else if let Some((prev, _)) = eff_do {
            eff_do = Some((prev, false));
        }
    }

    ResolvedNodeDash {
        dasharray: eff_da,
        dashoffset: eff_do,
        has_css_important: target_css_important,
    }
}

fn node_animates_paint<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
) -> PaintAnim {
    let mut anim = PaintAnim::default();
    for child in node.children().filter(|c| c.is_element()) {
        let name = child.tag_name().name();
        if (name == "animate" || name == "set")
            && let Some(attr) = child.attribute("attributeName")
        {
            let attr = attr.trim();
            if attr.eq_ignore_ascii_case("opacity") {
                anim.opacity = true;
            } else if attr.eq_ignore_ascii_case("fill-opacity") {
                anim.fill_opacity = true;
            } else if attr.eq_ignore_ascii_case("stroke-opacity") {
                anim.stroke_opacity = true;
            } else if attr.eq_ignore_ascii_case("stroke-width") {
                anim.stroke_width = true;
            } else if attr.eq_ignore_ascii_case("fill")
                || attr.eq_ignore_ascii_case("stroke")
                || attr.eq_ignore_ascii_case("stop-color")
                || attr.eq_ignore_ascii_case("color")
            {
                let is_color = attr.eq_ignore_ascii_case("color");
                let has_fixed = child
                    .attribute("values")
                    .into_iter()
                    .flat_map(|v| v.split(';'))
                    .chain(child.attribute("from"))
                    .chain(child.attribute("to"))
                    .chain(child.attribute("by"))
                    .any(|tok| is_fixed_paint_anim_token(tok, is_color));
                if has_fixed {
                    anim.fixed_paint = true;
                }
            }
        }
    }
    if !paint_keyframes.is_empty() {
        for rule in css_rules {
            if !rule.animates_paint.any() {
                continue;
            }
            if rule
                .selectors
                .iter()
                .any(|s| selector_specificity_if_matches_hover_ns(s, node, rule.namespaces.as_ref()).is_some())
            {
                anim.merge(rule.animates_paint);
            }
        }
        if let Some(style) = node.attribute("style") {
            apply_style_decls(style, |prop, val| {
                if prop == "animation" || prop == "animation-name" {
                    let mut toks = Vec::new();
                    collect_animation_tokens(val, &mut toks);
                    for tok in toks {
                        if let Some(&kf_anim) = paint_keyframes.get(tok.as_str()) {
                            anim.merge(kf_anim);
                        }
                    }
                }
            });
        }
    }
    anim
}

fn apply_style_decls_with_important<'a>(
    raw: &'a str,
    cb: impl FnMut(&str, &'a str, bool),
) {
    for_each_parsed_decl(raw, cb);
}

fn apply_style_decls<'a>(raw: &'a str, mut cb: impl FnMut(&str, &'a str)) {
    apply_style_decls_with_important(raw, |prop, val, _| cb(prop, val));
}

fn is_valid_css_length_unit(unit: &str) -> bool {
    if unit.is_empty() || unit == "%" {
        return true;
    }
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "px" | "cm"
            | "mm"
            | "q"
            | "in"
            | "pc"
            | "pt"
            | "em"
            | "rem"
            | "ex"
            | "rex"
            | "cap"
            | "rcap"
            | "ch"
            | "rch"
            | "ic"
            | "ric"
            | "lh"
            | "rlh"
            | "vw"
            | "vh"
            | "vi"
            | "vb"
            | "vmin"
            | "vmax"
            | "svw"
            | "svh"
            | "svi"
            | "svb"
            | "svmin"
            | "svmax"
            | "lvw"
            | "lvh"
            | "lvi"
            | "lvb"
            | "lvmin"
            | "lvmax"
            | "dvw"
            | "dvh"
            | "dvi"
            | "dvb"
            | "dvmin"
            | "dvmax"
            | "cqw"
            | "cqh"
            | "cqi"
            | "cqb"
            | "cqmin"
            | "cqmax"
    )
}

/// Evaluates simple constant CSS length math expressions (`calc(...)`, `min(...)`,
/// `max(...)`, `clamp(...)`) when all operands are numbers or absolute/matching length
/// units, returning `None` for expressions with `var(...)` or mixed relative units.
fn eval_simple_css_length_expr(raw: &str) -> Option<f32> {
    #[derive(Clone, Copy)]
    struct DimVal {
        val: f32,
        /// `None` = unitless number; `Some("")` = canonical `px`; `Some(u)` = specific relative unit.
        unit: Option<&'static str>,
    }

    fn unit_to_canonical(unit: &str) -> Option<(f32, Option<&'static str>)> {
        if unit.is_empty() {
            return Some((1.0, None));
        }
        match unit.to_ascii_lowercase().as_str() {
            "px" => Some((1.0, Some("px"))),
            "pt" => Some((96.0 / 72.0, Some("px"))),
            "pc" => Some((16.0, Some("px"))),
            "in" => Some((96.0, Some("px"))),
            "cm" => Some((96.0 / 2.54, Some("px"))),
            "mm" => Some((96.0 / 25.4, Some("px"))),
            "q" => Some((96.0 / 101.6, Some("px"))),
            "%" => Some((1.0, Some("%"))),
            "em" => Some((1.0, Some("em"))),
            "rem" => Some((1.0, Some("rem"))),
            "ex" => Some((1.0, Some("ex"))),
            "ch" => Some((1.0, Some("ch"))),
            "vw" => Some((1.0, Some("vw"))),
            "vh" => Some((1.0, Some("vh"))),
            "vmin" => Some((1.0, Some("vmin"))),
            "vmax" => Some((1.0, Some("vmax"))),
            _ => None,
        }
    }

    struct Parser<'a> {
        src: &'a str,
        pos: usize,
        depth: u8,
    }

    impl<'a> Parser<'a> {
        fn skip_ws(&mut self) {
            let b = self.src.as_bytes();
            while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }

        fn parse_add_sub(&mut self) -> Option<DimVal> {
            let mut lhs = self.parse_mul_div()?;
            loop {
                self.skip_ws();
                let b = self.src.as_bytes();
                if self.pos >= b.len() || (b[self.pos] != b'+' && b[self.pos] != b'-') {
                    break;
                }
                let op = b[self.pos];
                self.pos += 1;
                let rhs = self.parse_mul_div()?;
                let unit = match (lhs.unit, rhs.unit) {
                    (Some(a), Some(b)) if a == b => Some(a),
                    (None, None) => None,
                    (Some(a), None) if rhs.val == 0.0 => Some(a),
                    (None, Some(b)) if lhs.val == 0.0 => Some(b),
                    (Some("px"), None) | (None, Some("px")) => Some("px"),
                    _ => return None,
                };
                let val = if op == b'+' {
                    lhs.val + rhs.val
                } else {
                    lhs.val - rhs.val
                };
                if !val.is_finite() {
                    return None;
                }
                lhs = DimVal { val, unit };
            }
            Some(lhs)
        }

        fn parse_mul_div(&mut self) -> Option<DimVal> {
            let mut lhs = self.parse_unary()?;
            loop {
                self.skip_ws();
                let b = self.src.as_bytes();
                if self.pos >= b.len() || (b[self.pos] != b'*' && b[self.pos] != b'/') {
                    break;
                }
                let op = b[self.pos];
                self.pos += 1;
                let rhs = self.parse_unary()?;
                if op == b'*' {
                    let unit = match (lhs.unit, rhs.unit) {
                        (None, u) | (u, None) => u,
                        _ => return None,
                    };
                    let val = lhs.val * rhs.val;
                    if !val.is_finite() {
                        return None;
                    }
                    lhs = DimVal { val, unit };
                } else {
                    if rhs.unit.is_some() || rhs.val == 0.0 {
                        return None;
                    }
                    let val = lhs.val / rhs.val;
                    if !val.is_finite() {
                        return None;
                    }
                    lhs = DimVal {
                        val,
                        unit: lhs.unit,
                    };
                }
            }
            Some(lhs)
        }

        fn parse_unary(&mut self) -> Option<DimVal> {
            self.skip_ws();
            if self.depth >= 16 {
                return None;
            }
            let b = self.src.as_bytes();
            if self.pos < b.len() && b[self.pos] == b'+' {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_unary();
                self.depth -= 1;
                return v;
            }
            if self.pos < b.len() && b[self.pos] == b'-' {
                self.pos += 1;
                self.depth += 1;
                let mut v = self.parse_unary()?;
                self.depth -= 1;
                v.val = -v.val;
                return Some(v);
            }
            self.parse_primary()
        }

        fn parse_primary(&mut self) -> Option<DimVal> {
            self.skip_ws();
            if self.depth >= 16 {
                return None;
            }
            let b = self.src.as_bytes();
            if self.pos >= b.len() {
                return None;
            }
            if b[self.pos] == b'(' {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_add_sub()?;
                self.depth -= 1;
                self.skip_ws();
                if self.src.as_bytes().get(self.pos) != Some(&b')') {
                    return None;
                }
                self.pos += 1;
                return Some(v);
            }
            // Function call: `calc(...)`, `min(...)`, `max(...)`, `clamp(...)`
            if b[self.pos].is_ascii_alphabetic() {
                let start = self.pos;
                while self.pos < b.len() && b[self.pos].is_ascii_alphabetic() {
                    self.pos += 1;
                }
                let fname = &self.src[start..self.pos];
                if self.src.as_bytes().get(self.pos) != Some(&b'(') {
                    return None;
                }
                self.pos += 1;
                self.depth += 1;
                let mut args = Vec::new();
                loop {
                    args.push(self.parse_add_sub()?);
                    self.skip_ws();
                    if self.src.as_bytes().get(self.pos) == Some(&b',') {
                        self.pos += 1;
                        continue;
                    }
                    break;
                }
                self.depth -= 1;
                if self.src.as_bytes().get(self.pos) != Some(&b')') {
                    return None;
                }
                self.pos += 1;
                if fname.eq_ignore_ascii_case("calc") {
                    return (args.len() == 1).then(|| args[0]);
                }
                let first_arg = args.first()?;
                let mut unit = first_arg.unit;
                let mut all_prev_zero = first_arg.val == 0.0;
                for a in &args[1..] {
                    unit = match (unit, a.unit) {
                        (Some(u1), Some(u2)) if u1 == u2 => Some(u1),
                        (None, None) => None,
                        (Some(u), None) if a.val == 0.0 => Some(u),
                        (None, Some(u)) if all_prev_zero => Some(u),
                        (Some("px"), None) | (None, Some("px")) => Some("px"),
                        _ => return None,
                    };
                    all_prev_zero &= a.val == 0.0;
                }
                if fname.eq_ignore_ascii_case("min") {
                    let v = args.iter().map(|a| a.val).reduce(f32::min)?;
                    return Some(DimVal { val: v, unit });
                }
                if fname.eq_ignore_ascii_case("max") {
                    let v = args.iter().map(|a| a.val).reduce(f32::max)?;
                    return Some(DimVal { val: v, unit });
                }
                if fname.eq_ignore_ascii_case("clamp") && args.len() == 3 {
                    let v = args[1].val.min(args[2].val).max(args[0].val);
                    return Some(DimVal { val: v, unit });
                }
                return None;
            }
            // Number with optional unit.
            let num_start = self.pos;
            let mut has_digit = false;
            while self.pos < b.len() && b[self.pos].is_ascii_digit() {
                has_digit = true;
                self.pos += 1;
            }
            if self.pos < b.len() && b[self.pos] == b'.' {
                let after_dot = self.pos + 1;
                if after_dot < b.len() && b[after_dot].is_ascii_digit() {
                    self.pos = after_dot;
                    while self.pos < b.len() && b[self.pos].is_ascii_digit() {
                        has_digit = true;
                        self.pos += 1;
                    }
                }
            }
            if !has_digit {
                return None;
            }
            if self.pos < b.len() && (b[self.pos] == b'e' || b[self.pos] == b'E') {
                let mut exp = self.pos + 1;
                if exp < b.len() && (b[exp] == b'+' || b[exp] == b'-') {
                    exp += 1;
                }
                if exp < b.len() && b[exp].is_ascii_digit() {
                    self.pos = exp;
                    while self.pos < b.len() && b[self.pos].is_ascii_digit() {
                        self.pos += 1;
                    }
                }
            }
            let num = self.src[num_start..self.pos].parse::<f32>().ok()?;
            if !num.is_finite() {
                return None;
            }
            let unit_start = self.pos;
            if self.pos < b.len() && b[self.pos] == b'%' {
                self.pos += 1;
            } else {
                while self.pos < b.len() && b[self.pos].is_ascii_alphabetic() {
                    self.pos += 1;
                }
            }
            let (scale, canon_unit) = unit_to_canonical(&self.src[unit_start..self.pos])?;
            Some(DimVal {
                val: num * scale,
                unit: canon_unit,
            })
        }
    }

    let mut parser = Parser {
        src: raw.trim(),
        pos: 0,
        depth: 0,
    };
    let dim = parser.parse_add_sub()?;
    parser.skip_ws();
    if parser.pos != parser.src.len() {
        return None;
    }
    Some(dim.val)
}

fn parse_stroke_width_decl(raw: &str) -> Option<InheritOr<StrokeWidthVal<'_>>> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("inherit")
        || t.eq_ignore_ascii_case("unset")
        || t.eq_ignore_ascii_case("revert")
        || t.eq_ignore_ascii_case("revert-layer")
    {
        return Some(InheritOr::Inherit);
    }
    if t.eq_ignore_ascii_case("initial") {
        return Some(InheritOr::Value(StrokeWidthVal {
            raw: "1",
            positive: true,
        }));
    }
    let lower = t.to_ascii_lowercase();
    if lower.ends_with(')')
        && (lower.starts_with("calc(")
            || lower.starts_with("min(")
            || lower.starts_with("max(")
            || lower.starts_with("clamp(")
            || lower.starts_with("var("))
    {
        let positive = eval_simple_css_length_expr(t).is_none_or(|v| v > 1e-6);
        return Some(InheritOr::Value(StrokeWidthVal { raw: t, positive }));
    }
    // Parse a CSS `<number>` prefix followed by an optional `%` or valid CSS length unit.
    let bytes = t.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        let after_dot = i + 1;
        if after_dot < bytes.len() && bytes[after_dot].is_ascii_digit() {
            i = after_dot;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                has_digit = true;
                i += 1;
            }
        }
    }
    if !has_digit {
        return None;
    }
    // Consume scientific exponent only when followed by optional sign + digit (so `1em` keeps unit `em`).
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut exp_i = i + 1;
        if exp_i < bytes.len() && (bytes[exp_i] == b'+' || bytes[exp_i] == b'-') {
            exp_i += 1;
        }
        if exp_i < bytes.len() && bytes[exp_i].is_ascii_digit() {
            i = exp_i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    let unit = &t[i..];
    if !is_valid_css_length_unit(unit) {
        return None;
    }
    let v = t[..i].parse::<f32>().ok()?;
    (v.is_finite() && v >= 0.0).then_some(InheritOr::Value(StrokeWidthVal {
        raw: t,
        positive: v > 0.0,
    }))
}

fn parse_opacity_inherit_or(raw: &str, inherited_prop: bool) -> Option<InheritOr<f32>> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("inherit") {
        return Some(InheritOr::Inherit);
    }
    if t.eq_ignore_ascii_case("initial") {
        return Some(InheritOr::Value(1.0));
    }
    if t.eq_ignore_ascii_case("unset") {
        return Some(if inherited_prop {
            InheritOr::Inherit
        } else {
            InheritOr::Value(1.0)
        });
    }
    if let Some(pct) = t.strip_suffix('%') {
        let v = pct.parse::<f32>().ok()?;
        return v
            .is_finite()
            .then_some(InheritOr::Value((v / 100.0).clamp(0.0, 1.0)));
    }
    let v = t.parse::<f32>().ok()?;
    v.is_finite().then_some(InheritOr::Value(v.clamp(0.0, 1.0)))
}

fn is_baked_style_prop(prop: &str) -> bool {
    prop.eq_ignore_ascii_case("color")
        || prop.eq_ignore_ascii_case("fill")
        || prop.eq_ignore_ascii_case("stroke")
        || prop.eq_ignore_ascii_case("fill-opacity")
        || prop.eq_ignore_ascii_case("stroke-opacity")
        || prop.eq_ignore_ascii_case("stroke-width")
        || prop.eq_ignore_ascii_case("opacity")
        || prop.eq_ignore_ascii_case("visibility")
        || prop.eq_ignore_ascii_case("display")
}

fn parse_visibility_decl(raw: &str) -> Option<InheritOr<bool>> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("inherit") || t.eq_ignore_ascii_case("unset") {
        Some(InheritOr::Inherit)
    } else if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("collapse") {
        Some(InheritOr::Value(true))
    } else if t.eq_ignore_ascii_case("visible") || t.eq_ignore_ascii_case("initial") {
        Some(InheritOr::Value(false))
    } else {
        None
    }
}

fn parse_paint_order_decl(raw: &str) -> Option<InheritOr<bool>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("unset") {
        return Some(InheritOr::Inherit);
    }
    if trimmed.eq_ignore_ascii_case("normal") || trimmed.eq_ignore_ascii_case("initial") {
        return Some(InheritOr::Value(false));
    }
    let mut fill_pos = None;
    let mut stroke_pos = None;
    let mut markers_pos = None;
    for (idx, tok) in trimmed.split_whitespace().enumerate() {
        if tok.eq_ignore_ascii_case("fill") {
            if fill_pos.is_some() {
                return None;
            }
            fill_pos = Some(idx);
        } else if tok.eq_ignore_ascii_case("stroke") {
            if stroke_pos.is_some() {
                return None;
            }
            stroke_pos = Some(idx);
        } else if tok.eq_ignore_ascii_case("markers") {
            if markers_pos.is_some() {
                return None;
            }
            markers_pos = Some(idx);
        } else {
            return None;
        }
    }
    Some(InheritOr::Value(match (stroke_pos, fill_pos) {
        (Some(s), Some(f)) => s < f,
        (Some(_), None) => true,
        (None, _) => false,
    }))
}

fn rule_best_specificity(
    rule: &PaintCssRule<'_>,
    node: roxmltree::Node<'_, '_>,
) -> Option<(u16, u16, u16)> {
    rule.selectors
        .iter()
        .filter_map(|s| selector_specificity_if_matches_ns(s, node, rule.namespaces.as_ref()))
        .max()
}

fn resolve_stop_color_local<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
) -> Option<&'a str> {
    let mut color: Option<(&'a str, CascadePriority)> = node
        .attribute("stop-color")
        .map(|v| (v, CascadePriority::PRESENTATION));
    for (rule_idx, rule) in css_rules.iter().enumerate() {
        let Some(sc) = rule.stop_color else {
            continue;
        };
        let Some(spec) = rule_best_specificity(rule, node) else {
            continue;
        };
        let prio = CascadePriority::css(sc.important, spec, rule_idx);
        if color.is_none_or(|(_, cur)| prio >= cur) {
            color = Some((sc.val, prio));
        }
    }
    if let Some(style) = node.attribute("style") {
        let mut decl_idx = 0usize;
        apply_style_decls_with_important(style, |prop, val, important| {
            decl_idx += 1;
            if prop == "stop-color" {
                let prio = CascadePriority::inline(important, decl_idx);
                if color.is_none_or(|(_, cur)| prio >= cur) {
                    color = Some((val, prio));
                }
            }
        });
    }
    color.map(|(v, _)| v)
}

fn resolve_stop_color<'a>(
    stop: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
) -> Option<&'a str> {
    let mut cur = stop;
    for _ in 0..=128 {
        let val = resolve_stop_color_local(cur, css_rules);
        match val {
            Some(v) if v.trim().eq_ignore_ascii_case("inherit") => {
                cur = cur.parent_element()?;
            }
            other => return other,
        }
    }
    None
}

fn normalize_paint_opt(val: &str) -> Option<&str> {
    let t = val.trim();
    if t.is_empty()
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("transparent")
    {
        None
    } else {
        Some(t)
    }
}

fn is_white_paint(raw: &str) -> bool {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("#fff")
        || s.eq_ignore_ascii_case("#ffffff")
        || s.eq_ignore_ascii_case("#ffff")
        || s.eq_ignore_ascii_case("#ffffffff")
        || s.eq_ignore_ascii_case("white")
    {
        return true;
    }
    let compact: String = s
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if compact == "rgb(255,255,255)" || compact == "rgb(100%,100%,100%)" {
        return true;
    }
    if let Some(inner) = compact.strip_prefix("rgba(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 4
            && parts[0] == "255"
            && parts[1] == "255"
            && parts[2] == "255"
            && parts[3].parse::<f32>().is_ok_and(|a| a > 0.01)
        {
            return true;
        }
    }
    false
}

fn parse_url_id(val: &str) -> Option<&str> {
    let s = val.trim();
    let rest = s.strip_prefix("url(")?;
    let end = rest.find(')')?;
    if !rest[end + 1..].trim().is_empty() {
        return None;
    }
    let inner = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'');
    inner.strip_prefix('#')
}

fn clip_path_uses_object_bounding_box<'a>(
    clip_val: &str,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    depth: u8,
) -> bool {
    let trimmed = clip_val.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return false;
    }
    if depth > 4 {
        return true;
    }
    let Some(id) = parse_url_id(trimmed) else {
        return true;
    };
    let Some(&node) = by_id.get(id) else {
        return false;
    };
    if node.tag_name().name() != "clipPath" {
        return false;
    }
    if node
        .attribute("clipPathUnits")
        .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"))
    {
        return true;
    }
    let resolved = resolve_node_paint_state(node, PaintInherit::root_default(), css_rules, paint_keyframes);
    if let Some(chained) = resolved.clip_path
        && clip_path_uses_object_bounding_box(chained, css_rules, paint_keyframes, by_id, depth + 1)
    {
        return true;
    }
    for child in node.children().filter(|c| c.is_element()) {
        let child_res = resolve_node_paint_state(child, resolved.next_inh, css_rules, paint_keyframes);
        if let Some(chained) = child_res.clip_path
            && clip_path_uses_object_bounding_box(
                chained,
                css_rules,
                paint_keyframes,
                by_id,
                depth + 1,
            )
        {
            return true;
        }
    }
    false
}

/// Evaluates whether a `<filter>` primitive DAG guarantees both:
/// 1. Every non-transparent output pixel retains the exact RGB ink of `SourceGraphic`, and
/// 2. Output alpha does not depend on `SourceGraphic`'s RGB channels (so rasterizing
///    `currentColor` as black before applying tint yields identical alpha to rasterizing
///    with the inherited color).
///
/// This preserves alpha-only filters such as Matita's 383 pencil-tooth icons
/// (`feTurbulence -> feColorMatrix -> feComposite operator="in"`) and alpha-only
/// `feComponentTransfer`, while rejecting RGB-synthesizing or luminance-dependent filters
/// (`feFlood`, `feComposite operator="arithmetic"`, `in="SourceAlpha"`, `luminanceToAlpha`
/// on `SourceGraphic`).
fn is_valid_css_color_decl(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return false;
    }
    if t.eq_ignore_ascii_case("inherit")
        || t.eq_ignore_ascii_case("initial")
        || t.eq_ignore_ascii_case("unset")
        || t.eq_ignore_ascii_case("revert")
        || t.eq_ignore_ascii_case("revert-layer")
        || t.eq_ignore_ascii_case("currentcolor")
        || t.eq_ignore_ascii_case("transparent")
    {
        return true;
    }
    if parse_paint_rgba(t).is_some() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower.ends_with(')')
        && (lower.starts_with("var(")
            || lower.starts_with("color(")
            || lower.starts_with("color-mix(")
            || lower.starts_with("hwb(")
            || lower.starts_with("lab(")
            || lower.starts_with("lch(")
            || lower.starts_with("oklab(")
            || lower.starts_with("oklch(")
            || lower.starts_with("light-dark("))
}

fn resolve_flood_color_is_dynamic<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
) -> bool {
    if node.children().any(|c| {
        c.is_element()
            && matches!(c.tag_name().name(), "animate" | "set")
            && c.attribute("attributeName")
                .is_some_and(|a| a.trim().eq_ignore_ascii_case("flood-color"))
    }) {
        return true;
    }
    let mut decl: Option<(&str, CascadePriority)> = None;
    let mut assign = |val: &'a str, prio: CascadePriority| {
        if is_valid_css_color_decl(val) && decl.as_ref().is_none_or(|(_, cur)| prio >= *cur) {
            decl = Some((val, prio));
        }
    };
    if let Some(v) = node.attribute("flood-color") {
        let t = v.trim();
        if !t.is_empty() {
            assign(t, CascadePriority::PRESENTATION);
        }
    }
    for (rule_idx, rule) in css_rules.iter().enumerate() {
        let Some(spec) = rule_best_specificity(rule, node) else {
            continue;
        };
        if let Some(fc) = rule.flood_color {
            assign(fc.val, CascadePriority::css(fc.important, spec, rule_idx));
        }
    }
    if let Some(style) = node.attribute("style") {
        let mut decl_idx = 0usize;
        apply_style_decls_with_important(style, |prop, val, important| {
            decl_idx += 1;
            if prop == "flood-color" {
                assign(val, CascadePriority::inline(important, decl_idx));
            }
        });
    }
    decl.is_some_and(|(v, _)| {
        let lower = v.to_ascii_lowercase();
        lower == "inherit"
            || lower.contains("currentcolor")
            || lower.contains("var(")
            || lower.contains("light-dark(")
    })
}

fn single_filter_preserves_source_color<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
) -> bool {
    if node.attribute("href").is_some()
        || node
            .attribute(("http://www.w3.org/1999/xlink", "href"))
            .is_some()
    {
        return false;
    }

    #[derive(Clone, Copy)]
    struct FilterSignal {
        rgb_is_source: bool,
        rgb_depends_on_source_rgb: bool,
        alpha_indep_of_source_rgb: bool,
    }

    impl FilterSignal {
        const SOURCE_GRAPHIC: Self = Self {
            rgb_is_source: true,
            rgb_depends_on_source_rgb: true,
            alpha_indep_of_source_rgb: true,
        };
        const SOURCE_ALPHA: Self = Self {
            rgb_is_source: false,
            rgb_depends_on_source_rgb: false,
            alpha_indep_of_source_rgb: true,
        };
        const INDEPENDENT_COLOR: Self = Self {
            rgb_is_source: false,
            rgb_depends_on_source_rgb: false,
            alpha_indep_of_source_rgb: true,
        };
        const OPAQUE_UNKNOWN: Self = Self {
            rgb_is_source: false,
            rgb_depends_on_source_rgb: true,
            alpha_indep_of_source_rgb: false,
        };
    }

    fn parse_f32_list(raw: &str) -> Vec<f32> {
        raw.split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect()
    }

    fn transfer_func_is_identity(parent: roxmltree::Node<'_, '_>, func_tag: &str) -> bool {
        let mut last: Option<roxmltree::Node<'_, '_>> = None;
        for c in parent.children().filter(|c| c.is_element()) {
            if c.tag_name().name() == func_tag {
                last = Some(c);
            }
        }
        let Some(func) = last else {
            return true;
        };
        let kind = func.attribute("type").map(str::trim).unwrap_or("identity");
        if kind.eq_ignore_ascii_case("identity") {
            return true;
        }
        if kind.eq_ignore_ascii_case("linear") {
            let slope = func
                .attribute("slope")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            let intercept = func
                .attribute("intercept")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(0.0);
            return (slope - 1.0).abs() <= 1e-6 && intercept.abs() <= 1e-6;
        }
        if kind.eq_ignore_ascii_case("gamma") {
            let amp = func
                .attribute("amplitude")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            let exp = func
                .attribute("exponent")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            let off = func
                .attribute("offset")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(0.0);
            return (amp - 1.0).abs() <= 1e-6 && (exp - 1.0).abs() <= 1e-6 && off.abs() <= 1e-6;
        }
        false
    }

    fn transfer_func_preserves_zero(parent: roxmltree::Node<'_, '_>, func_tag: &str) -> bool {
        let mut last: Option<roxmltree::Node<'_, '_>> = None;
        for c in parent.children().filter(|c| c.is_element()) {
            if c.tag_name().name() == func_tag {
                last = Some(c);
            }
        }
        let Some(func) = last else {
            return true;
        };
        let kind = func.attribute("type").map(str::trim).unwrap_or("identity");
        if kind.eq_ignore_ascii_case("identity") {
            return true;
        }
        if kind.eq_ignore_ascii_case("linear") {
            let intercept = func
                .attribute("intercept")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(0.0);
            return intercept.abs() <= 1e-6;
        }
        if kind.eq_ignore_ascii_case("gamma") {
            let exp = func
                .attribute("exponent")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            let off = func
                .attribute("offset")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(0.0);
            return exp > 0.0 && off.abs() <= 1e-6;
        }
        if kind.eq_ignore_ascii_case("table") || kind.eq_ignore_ascii_case("discrete") {
            let vals = func
                .attribute("tableValues")
                .map(parse_f32_list)
                .unwrap_or_default();
            return vals.first().is_none_or(|&v| v.abs() <= 1e-6);
        }
        false
    }

    let mut results: std::collections::HashMap<&str, FilterSignal> =
        std::collections::HashMap::new();
    let mut has_primitive = false;
    let mut last = FilterSignal::SOURCE_GRAPHIC;

    let resolve_in = |attr: Option<&str>,
                      has_prev: bool,
                      prev: FilterSignal,
                      map: &std::collections::HashMap<&str, FilterSignal>|
     -> FilterSignal {
        match attr.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                if has_prev {
                    prev
                } else {
                    FilterSignal::SOURCE_GRAPHIC
                }
            }
            Some("SourceGraphic") => FilterSignal::SOURCE_GRAPHIC,
            Some("SourceAlpha") => FilterSignal::SOURCE_ALPHA,
            Some("BackgroundImage")
            | Some("BackgroundAlpha")
            | Some("FillPaint")
            | Some("StrokePaint") => FilterSignal::OPAQUE_UNKNOWN,
            Some(name) => map.get(name).copied().unwrap_or(FilterSignal::OPAQUE_UNKNOWN),
        }
    };

    for child in node.children().filter(|c| c.is_element()) {
        let tag = child.tag_name().name();
        let out = match tag {
            "feGaussianBlur" | "feOffset" | "feMorphology" | "feTile" => {
                resolve_in(child.attribute("in"), has_primitive, last, &results)
            }
            "feDisplacementMap" => {
                let in1 = resolve_in(child.attribute("in"), has_primitive, last, &results);
                let in2 = resolve_in(child.attribute("in2"), has_primitive, last, &results);
                let in2_depends =
                    in2.rgb_depends_on_source_rgb || !in2.alpha_indep_of_source_rgb;
                let alpha_indep = in1.alpha_indep_of_source_rgb && !in2_depends;
                FilterSignal {
                    rgb_is_source: in1.rgb_is_source && alpha_indep,
                    rgb_depends_on_source_rgb: in1.rgb_depends_on_source_rgb || in2_depends,
                    alpha_indep_of_source_rgb: alpha_indep,
                }
            }
            "feTurbulence" => FilterSignal::INDEPENDENT_COLOR,
            "feFlood" => {
                // `feFlood` with `flood-color="currentColor"` / `inherit` (from XML, `<style>`, or inline style)
                // depends on external color.
                if resolve_flood_color_is_dynamic(child, css_rules) {
                    FilterSignal::OPAQUE_UNKNOWN
                } else {
                    FilterSignal::INDEPENDENT_COLOR
                }
            }
            "feImage" => {
                // Local SVG fragment `href="#id"` can render `currentColor` elements and
                // therefore depend on external inherited color; raster data URIs do not.
                let href = child
                    .attribute("href")
                    .or_else(|| child.attribute(("http://www.w3.org/1999/xlink", "href")))
                    .map(str::trim)
                    .unwrap_or("");
                if href.starts_with('#') {
                    FilterSignal::OPAQUE_UNKNOWN
                } else {
                    FilterSignal::INDEPENDENT_COLOR
                }
            }
            "feColorMatrix" => {
                let in1 = resolve_in(child.attribute("in"), has_primitive, last, &results);
                let kind = child.attribute("type").map(str::trim).unwrap_or("matrix");
                if kind.eq_ignore_ascii_case("luminanceToAlpha") {
                    FilterSignal {
                        rgb_is_source: false,
                        rgb_depends_on_source_rgb: false,
                        alpha_indep_of_source_rgb: !in1.rgb_depends_on_source_rgb,
                    }
                } else if kind.eq_ignore_ascii_case("saturate")
                    || kind.eq_ignore_ascii_case("hueRotate")
                {
                    FilterSignal {
                        rgb_is_source: false,
                        rgb_depends_on_source_rgb: in1.rgb_depends_on_source_rgb,
                        alpha_indep_of_source_rgb: in1.alpha_indep_of_source_rgb,
                    }
                } else if kind.eq_ignore_ascii_case("matrix") {
                    let nums = child
                        .attribute("values")
                        .map(parse_f32_list)
                        .unwrap_or_default();
                    if nums.len() == 20 {
                        let alpha_reads_rgb = nums[15].abs() > 1e-6
                            || nums[16].abs() > 1e-6
                            || nums[17].abs() > 1e-6;
                        let rgb_identity = (nums[0] - 1.0).abs() <= 1e-6
                            && nums[1].abs() <= 1e-6
                            && nums[2].abs() <= 1e-6
                            && nums[3].abs() <= 1e-6
                            && nums[4].abs() <= 1e-6
                            && nums[5].abs() <= 1e-6
                            && (nums[6] - 1.0).abs() <= 1e-6
                            && nums[7].abs() <= 1e-6
                            && nums[8].abs() <= 1e-6
                            && nums[9].abs() <= 1e-6
                            && nums[10].abs() <= 1e-6
                            && nums[11].abs() <= 1e-6
                            && (nums[12] - 1.0).abs() <= 1e-6
                            && nums[13].abs() <= 1e-6
                            && nums[14].abs() <= 1e-6;
                        let alpha_indep = in1.alpha_indep_of_source_rgb
                            && (!alpha_reads_rgb || !in1.rgb_depends_on_source_rgb);
                        let alpha_preserves_zero = nums[19].abs() <= 1e-6;
                        FilterSignal {
                            rgb_is_source: rgb_identity
                                && alpha_preserves_zero
                                && in1.rgb_is_source
                                && alpha_indep,
                            rgb_depends_on_source_rgb: in1.rgb_depends_on_source_rgb
                                || !in1.alpha_indep_of_source_rgb,
                            alpha_indep_of_source_rgb: alpha_indep,
                        }
                    } else if child.attribute("values").is_none() {
                        // Missing `values` defaults to identity matrix in SVG/usvg.
                        in1
                    } else {
                        FilterSignal::OPAQUE_UNKNOWN
                    }
                } else {
                    FilterSignal::OPAQUE_UNKNOWN
                }
            }
            "feComponentTransfer" => {
                let in1 = resolve_in(child.attribute("in"), has_primitive, last, &results);
                let rgb_identity = transfer_func_is_identity(child, "feFuncR")
                    && transfer_func_is_identity(child, "feFuncG")
                    && transfer_func_is_identity(child, "feFuncB");
                let alpha_preserves_zero = transfer_func_preserves_zero(child, "feFuncA");
                FilterSignal {
                    rgb_is_source: rgb_identity && alpha_preserves_zero && in1.rgb_is_source,
                    rgb_depends_on_source_rgb: in1.rgb_depends_on_source_rgb
                        || !in1.alpha_indep_of_source_rgb,
                    alpha_indep_of_source_rgb: in1.alpha_indep_of_source_rgb,
                }
            }
            "feComposite" => {
                let op = child
                    .attribute("operator")
                    .map(str::trim)
                    .unwrap_or("over");
                let in1 = resolve_in(child.attribute("in"), has_primitive, last, &results);
                let in2 = resolve_in(child.attribute("in2"), has_primitive, last, &results);
                let combined_alpha_indep =
                    in1.alpha_indep_of_source_rgb && in2.alpha_indep_of_source_rgb;
                let combined_rgb_dep = in1.rgb_depends_on_source_rgb
                    || in2.rgb_depends_on_source_rgb
                    || !combined_alpha_indep;
                if op.eq_ignore_ascii_case("in") || op.eq_ignore_ascii_case("out") {
                    // `SourceIn` / `SourceOut` keep unpremultiplied RGB strictly from `in`,
                    // while premultiplied RGB and alpha depend on both `in` and `in2`.
                    FilterSignal {
                        rgb_is_source: in1.rgb_is_source,
                        rgb_depends_on_source_rgb: combined_rgb_dep,
                        alpha_indep_of_source_rgb: combined_alpha_indep,
                    }
                } else if op.eq_ignore_ascii_case("over")
                    || op.eq_ignore_ascii_case("atop")
                    || op.eq_ignore_ascii_case("xor")
                {
                    FilterSignal {
                        rgb_is_source: in1.rgb_is_source && in2.rgb_is_source,
                        rgb_depends_on_source_rgb: combined_rgb_dep,
                        alpha_indep_of_source_rgb: combined_alpha_indep,
                    }
                } else {
                    FilterSignal::OPAQUE_UNKNOWN
                }
            }
            "feMerge" => {
                let mut any_node = false;
                let mut rgb_is_source = true;
                let mut rgb_dep = false;
                let mut alpha_indep = true;
                for m in child
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "feMergeNode")
                {
                    any_node = true;
                    let sig = resolve_in(m.attribute("in"), has_primitive, last, &results);
                    rgb_is_source &= sig.rgb_is_source;
                    rgb_dep |= sig.rgb_depends_on_source_rgb || !sig.alpha_indep_of_source_rgb;
                    alpha_indep &= sig.alpha_indep_of_source_rgb;
                }
                if any_node {
                    FilterSignal {
                        rgb_is_source,
                        rgb_depends_on_source_rgb: rgb_dep,
                        alpha_indep_of_source_rgb: alpha_indep,
                    }
                } else {
                    FilterSignal::OPAQUE_UNKNOWN
                }
            }
            "feBlend" => {
                let mode = child.attribute("mode").map(str::trim).unwrap_or("normal");
                if mode.eq_ignore_ascii_case("normal") {
                    let in1 = resolve_in(child.attribute("in"), has_primitive, last, &results);
                    let in2 = resolve_in(child.attribute("in2"), has_primitive, last, &results);
                    let combined_alpha_indep =
                        in1.alpha_indep_of_source_rgb && in2.alpha_indep_of_source_rgb;
                    FilterSignal {
                        rgb_is_source: in1.rgb_is_source && in2.rgb_is_source,
                        rgb_depends_on_source_rgb: in1.rgb_depends_on_source_rgb
                            || in2.rgb_depends_on_source_rgb
                            || !combined_alpha_indep,
                        alpha_indep_of_source_rgb: combined_alpha_indep,
                    }
                } else {
                    FilterSignal::OPAQUE_UNKNOWN
                }
            }
            _ => FilterSignal::OPAQUE_UNKNOWN,
        };
        if let Some(res) = child.attribute("result").map(str::trim).filter(|s| !s.is_empty()) {
            results.insert(res, out);
        }
        has_primitive = true;
        last = out;
    }

    !has_primitive || (last.rgb_is_source && last.alpha_indep_of_source_rgb)
}

fn filter_introduces_color<'a>(
    filter_val: &str,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
) -> bool {
    let trimmed = filter_val.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut saw_token = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut paren = 0usize;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b if b.is_ascii_whitespace() && paren == 0 => break,
                _ => {}
            }
            i += 1;
        }
        let tok = trimmed[start..i].trim();
        if tok.is_empty() {
            continue;
        }
        saw_token = true;
        if let Some(id) = parse_url_id(tok) {
            let Some(&node) = by_id.get(id) else {
                return true;
            };
            if node.tag_name().name() != "filter"
                || !single_filter_preserves_source_color(node, css_rules)
            {
                return true;
            }
        } else {
            let lower = tok.to_ascii_lowercase();
            if !(lower.starts_with("blur(")
                && lower.ends_with(')')
                && !lower[5..lower.len() - 1].contains('('))
            {
                return true;
            }
        }
    }
    !saw_token
}

fn gradient_is_white_only<'a>(
    id: &str,
    css_rules: &[PaintCssRule<'a>],
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    depth: u8,
) -> Option<bool> {
    if depth > 4 {
        return None;
    }
    let node = *by_id.get(id)?;
    let tag = node.tag_name().name();
    if tag != "linearGradient" && tag != "radialGradient" {
        return None;
    }
    let mut found_stop = false;
    for child in node.children().filter(|c| c.is_element() && c.tag_name().name() == "stop") {
        let color = resolve_stop_color(child, css_rules);
        let effective = color.unwrap_or("black");
        if !is_white_paint(effective) {
            return Some(false);
        }
        found_stop = true;
    }
    if found_stop {
        return Some(true);
    }
    let href = node
        .attribute("href")
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
        .and_then(|h| h.trim().strip_prefix('#'))?;
    gradient_is_white_only(href, css_rules, by_id, depth + 1)
}

fn ancestor_paint_inherit<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
) -> PaintInherit<'a> {
    let mut chain = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n.is_element() {
            chain.push(n);
        }
        cur = n.parent_element();
    }
    chain.reverse();
    let mut inh = PaintInherit::root_default();
    for anc in chain {
        let resolved = resolve_node_paint_state(anc, inh, css_rules, paint_keyframes);
        inh = resolved.next_inh;
    }
    // `opacity` is a non-inherited group compositing factor, not inherited by
    // paint-server definitions referenced via `url(#...)`.
    inh.opacity = 1.0;
    inh
}

/// Resolves `"currentColor"` against a local ancestor/element `color` property
/// when present. Returns `None` if `"currentColor"` still depends on the
/// external inherited text color, or `Some(resolved_paint)` for fixed paints.
fn resolve_local_paint<'a>(val: &'a str, local_color: Option<&'a str>) -> Option<&'a str> {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        local_color
    } else {
        Some(trimmed)
    }
}

fn paint_server_current_color_status<'a>(
    id: &str,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    server_depth: u8,
) -> Option<PaintServerCc> {
    if server_depth > 4 {
        return None;
    }
    let node = *by_id.get(id)?;
    let tag = node.tag_name().name();
    match tag {
        "linearGradient" | "radialGradient" => {
            let grad_inh = ancestor_paint_inherit(node, css_rules, paint_keyframes);
            let mut has_cc = false;
            let mut has_fixed = false;
            for child in node
                .children()
                .filter(|c| c.is_element() && c.tag_name().name() == "stop")
            {
                let stop_state = resolve_node_paint_state(child, grad_inh, css_rules, paint_keyframes);
                if stop_state.animates_fixed_paint {
                    has_fixed = true;
                }
                let effective = resolve_stop_color(child, css_rules).unwrap_or("black");
                if resolve_local_paint(effective, stop_state.next_inh.color).is_none() {
                    has_cc = true;
                } else {
                    has_fixed = true;
                }
            }
            if has_cc || has_fixed {
                return Some(match (has_cc, has_fixed) {
                    (true, false) => PaintServerCc::PureCurrentColor,
                    (false, true) => PaintServerCc::Fixed,
                    _ => PaintServerCc::Mixed,
                });
            }
            let href = node
                .attribute("href")
                .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                .and_then(|h| h.trim().strip_prefix('#'))?;
            paint_server_current_color_status(
                href,
                css_rules,
                paint_keyframes,
                by_id,
                server_depth + 1,
            )
        }
        "pattern" => {
            let pat_inh = ancestor_paint_inherit(node, css_rules, paint_keyframes);
            let mut check = PaintCheck::ClassifyCurrentColor {
                has_cc: false,
                has_fixed: false,
            };
            let mut saw_child = false;
            for child in node.children().filter(|c| c.is_element()) {
                saw_child = true;
                if !inspect_paint_node(
                    child,
                    pat_inh,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    &mut check,
                    0,
                    server_depth.saturating_add(1),
                ) {
                    return Some(PaintServerCc::Mixed);
                }
            }
            let PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } = check else {
                return None;
            };
            if has_cc || has_fixed {
                return Some(match (has_cc, has_fixed) {
                    (true, false) => PaintServerCc::PureCurrentColor,
                    (false, true) => PaintServerCc::Fixed,
                    _ => PaintServerCc::Mixed,
                });
            }
            if !saw_child
                && let Some(href) = node
                    .attribute("href")
                    .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                    .and_then(|h| h.trim().strip_prefix('#'))
            {
                return paint_server_current_color_status(
                    href,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    server_depth + 1,
                );
            }
            Some(PaintServerCc::Fixed)
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn check_paint_value<'a>(
    node: Option<roxmltree::Node<'a, 'a>>,
    val: &'a str,
    local_color: Option<&'a str>,
    is_implicit_black: bool,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    check: &mut PaintCheck,
    server_depth: u8,
) -> bool {
    let Some(effective_val) = resolve_local_paint(val, local_color) else {
        // External inherited `currentColor` (no local `color` property shadowing it).
        match check {
            PaintCheck::PureCurrentColor { found_current } => {
                *found_current = true;
                return true;
            }
            PaintCheck::ClassifyCurrentColor { has_cc, .. } => {
                *has_cc = true;
                return true;
            }
            PaintCheck::WhiteOnly { .. } | PaintCheck::Monochrome(_) => return false,
        }
    };
    match check {
        PaintCheck::PureCurrentColor { found_current } => {
            if let Some(id) = parse_url_id(effective_val) {
                match paint_server_current_color_status(
                    id,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    server_depth,
                ) {
                    Some(PaintServerCc::PureCurrentColor) => {
                        *found_current = true;
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        }
        PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
            if let Some((id, fallback)) = parse_paint_url_and_fallback(effective_val) {
                if node.is_some_and(shape_has_zero_area_obb)
                    && gradient_uses_obb(id, by_id, 0)
                {
                    if let Some(fb) = fallback {
                        return check_paint_value(
                            None,
                            fb,
                            local_color,
                            false,
                            css_rules,
                            paint_keyframes,
                            by_id,
                            check,
                            server_depth,
                        );
                    }
                    return true;
                }
                match paint_server_current_color_status(
                    id,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    server_depth,
                ) {
                    Some(PaintServerCc::PureCurrentColor) => {
                        *has_cc = true;
                        true
                    }
                    Some(PaintServerCc::Fixed) => {
                        *has_fixed = true;
                        true
                    }
                    Some(PaintServerCc::Mixed) | None => {
                        *has_cc = true;
                        *has_fixed = true;
                        false
                    }
                }
            } else {
                *has_fixed = true;
                true
            }
        }
        PaintCheck::WhiteOnly { found_white } => {
            if let Some(id) = parse_url_id(effective_val) {
                return match gradient_is_white_only(id, css_rules, by_id, 0) {
                    Some(true) => {
                        *found_white = true;
                        true
                    }
                    _ => false,
                };
            }
            if is_white_paint(effective_val) {
                *found_white = true;
                true
            } else {
                false
            }
        }
        PaintCheck::Monochrome(analysis) => {
            if let Some(id) = parse_url_id(effective_val) {
                if !inspect_gradient_monochrome(id, css_rules, by_id, analysis, 0) {
                    return false;
                }
            } else {
                let Some(rgb) = parse_paint_rgb(effective_val) else {
                    return false;
                };
                if !is_monochrome_ink_rgb(rgb) {
                    return false;
                }
                match analysis.ink {
                    None => analysis.ink = Some(rgb),
                    Some(prev) if rgb_close(prev, rgb) => {}
                    Some(_) => return false,
                }
            }
            if is_implicit_black {
                analysis.used_implicit_black = true;
            }
            true
        }
    }
}

struct ResolvedNodePaint<'a> {
    display_none: bool,
    visibility_hidden: bool,
    local_opacity: f32,
    opacity_was_inherit: bool,
    local_opacity_animated: bool,
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    eff_fill_opacity: f32,
    eff_stroke_opacity: f32,
    eff_stroke_width_positive: bool,
    mask_val: Option<&'a str>,
    filter_val: Option<&'a str>,
    clip_path: Option<&'a str>,
    animates_fixed_paint: bool,
    explicit_inherit_bits: u8,
    stroke_width_inherited: bool,
    next_inh: PaintInherit<'a>,
}

const IMP_COLOR_BIT: u8 = 1 << 0;
const IMP_FILL_BIT: u8 = 1 << 1;
const IMP_STROKE_BIT: u8 = 1 << 2;
const IMP_FILL_OPACITY_BIT: u8 = 1 << 3;
const IMP_STROKE_OPACITY_BIT: u8 = 1 << 4;
const IMP_STROKE_WIDTH_BIT: u8 = 1 << 5;
const IMP_VISIBILITY_BIT: u8 = 1 << 6;

fn stroke_width_is_font_relative(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.ends_with("rem") {
        return false;
    }
    lower.ends_with("em")
        || lower.ends_with("ex")
        || lower.ends_with("ch")
        || lower.ends_with("lh")
        || lower.ends_with("cap")
        || lower.ends_with("ic")
}

/// Resolves effective inherited + cascaded paint properties for a single SVG
/// element using full CSS specificity, `!important`, inline `style="..."`,
/// XML presentation attributes, local `color`, `inherit`, and animated channels.
fn resolve_node_paint_state<'a>(
    node: roxmltree::Node<'a, 'a>,
    inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
) -> ResolvedNodePaint<'a> {
    let mut display_none: Option<(bool, CascadePriority)> = None;
    let mut visibility_decl: Option<(InheritOr<bool>, CascadePriority)> = None;
    let mut local_opacity: Option<(InheritOr<f32>, CascadePriority)> = None;
    let mut color_decl: Option<(&'a str, CascadePriority)> = None;
    let mut fill_decl: Option<(&'a str, CascadePriority)> = None;
    let mut stroke_decl: Option<(&'a str, CascadePriority)> = None;
    let mut fill_opacity_decl: Option<(InheritOr<f32>, CascadePriority)> = None;
    let mut stroke_opacity_decl: Option<(InheritOr<f32>, CascadePriority)> = None;
    let mut stroke_width_decl: Option<(InheritOr<StrokeWidthVal<'a>>, CascadePriority)> = None;
    let mut paint_order_decl: Option<(InheritOr<bool>, CascadePriority)> = None;
    let mut mask_decl: Option<(&'a str, CascadePriority)> = None;
    let mut filter_decl: Option<(&'a str, CascadePriority)> = None;
    let mut clip_path_decl: Option<(&'a str, CascadePriority)> = None;
    let mut marker_start_decl: Option<(&'a str, CascadePriority)> = None;
    let mut marker_mid_decl: Option<(&'a str, CascadePriority)> = None;
    let mut marker_end_decl: Option<(&'a str, CascadePriority)> = None;

    fn assign<T>(slot: &mut Option<(T, CascadePriority)>, val: T, prio: CascadePriority) {
        if slot.as_ref().is_none_or(|(_, cur)| prio >= *cur) {
            *slot = Some((val, prio));
        }
    }

    // 1. XML presentation attributes (lowest cascade priority).
    if let Some(v) = node.attribute("display") {
        assign(
            &mut display_none,
            v.trim().eq_ignore_ascii_case("none"),
            CascadePriority::PRESENTATION,
        );
    }
    if let Some(v) = node.attribute("visibility")
        && let Some(d) = parse_visibility_decl(v)
    {
        assign(&mut visibility_decl, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("opacity")
        && let Some(d) = parse_opacity_inherit_or(v, false)
    {
        assign(&mut local_opacity, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("color") {
        assign(&mut color_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("fill") {
        assign(&mut fill_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("stroke") {
        assign(&mut stroke_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("fill-opacity")
        && let Some(d) = parse_opacity_inherit_or(v, true)
    {
        assign(&mut fill_opacity_decl, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("stroke-opacity")
        && let Some(d) = parse_opacity_inherit_or(v, true)
    {
        assign(&mut stroke_opacity_decl, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("stroke-width")
        && let Some(d) = parse_stroke_width_decl(v)
    {
        assign(&mut stroke_width_decl, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("paint-order")
        && let Some(d) = parse_paint_order_decl(v)
    {
        assign(&mut paint_order_decl, d, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("mask") {
        assign(&mut mask_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("filter") {
        assign(&mut filter_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("clip-path") {
        assign(&mut clip_path_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("marker") {
        let t = v.trim();
        assign(&mut marker_start_decl, t, CascadePriority::PRESENTATION);
        assign(&mut marker_mid_decl, t, CascadePriority::PRESENTATION);
        assign(&mut marker_end_decl, t, CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("marker-start") {
        assign(&mut marker_start_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("marker-mid") {
        assign(&mut marker_mid_decl, v.trim(), CascadePriority::PRESENTATION);
    }
    if let Some(v) = node.attribute("marker-end") {
        assign(&mut marker_end_decl, v.trim(), CascadePriority::PRESENTATION);
    }

    // 2. Matching <style> rules (ordered by !important, specificity, source order).
    for (rule_idx, rule) in css_rules.iter().enumerate() {
        let Some(spec) = rule_best_specificity(rule, node) else {
            continue;
        };
        if let Some(d) = rule.display_none {
            assign(
                &mut display_none,
                d.val,
                CascadePriority::css(d.important, spec, rule_idx),
            );
        }
        if let Some(v) = rule.visibility_hidden {
            assign(
                &mut visibility_decl,
                v.val,
                CascadePriority::css(v.important, spec, rule_idx),
            );
        }
        if let Some(op) = rule.opacity {
            assign(
                &mut local_opacity,
                op.val,
                CascadePriority::css(op.important, spec, rule_idx),
            );
        }
        if let Some(c) = rule.color {
            assign(
                &mut color_decl,
                c.val,
                CascadePriority::css(c.important, spec, rule_idx),
            );
        }
        if let Some(f) = rule.fill {
            assign(
                &mut fill_decl,
                f.val,
                CascadePriority::css(f.important, spec, rule_idx),
            );
        }
        if let Some(s) = rule.stroke {
            assign(
                &mut stroke_decl,
                s.val,
                CascadePriority::css(s.important, spec, rule_idx),
            );
        }
        if let Some(fo) = rule.fill_opacity {
            assign(
                &mut fill_opacity_decl,
                fo.val,
                CascadePriority::css(fo.important, spec, rule_idx),
            );
        }
        if let Some(so) = rule.stroke_opacity {
            assign(
                &mut stroke_opacity_decl,
                so.val,
                CascadePriority::css(so.important, spec, rule_idx),
            );
        }
        if let Some(sw) = rule.stroke_width {
            assign(
                &mut stroke_width_decl,
                sw.val,
                CascadePriority::css(sw.important, spec, rule_idx),
            );
        }
        if let Some(po) = rule.paint_order_stroke_first {
            assign(
                &mut paint_order_decl,
                po.val,
                CascadePriority::css(po.important, spec, rule_idx),
            );
        }
        if let Some(m) = rule.mask {
            assign(
                &mut mask_decl,
                m.val,
                CascadePriority::css(m.important, spec, rule_idx),
            );
        }
        if let Some(fl) = rule.filter {
            assign(
                &mut filter_decl,
                fl.val,
                CascadePriority::css(fl.important, spec, rule_idx),
            );
        }
        if let Some(cp) = rule.clip_path {
            assign(
                &mut clip_path_decl,
                cp.val,
                CascadePriority::css(cp.important, spec, rule_idx),
            );
        }
        if let Some(ms) = rule.marker_start {
            assign(
                &mut marker_start_decl,
                ms.val,
                CascadePriority::css(ms.important, spec, rule_idx),
            );
        }
        if let Some(mm) = rule.marker_mid {
            assign(
                &mut marker_mid_decl,
                mm.val,
                CascadePriority::css(mm.important, spec, rule_idx),
            );
        }
        if let Some(me) = rule.marker_end {
            assign(
                &mut marker_end_decl,
                me.val,
                CascadePriority::css(me.important, spec, rule_idx),
            );
        }
    }

    // 3. Inline style="..." (beats non-important <style>; inline !important beats <style> !important).
    if let Some(style) = node.attribute("style") {
        let mut decl_idx = 0usize;
        apply_style_decls_with_important(style, |prop, val, important| {
            decl_idx += 1;
            let prio = CascadePriority::inline(important, decl_idx);
            match prop {
                "display" => assign(&mut display_none, val.eq_ignore_ascii_case("none"), prio),
                "visibility" => {
                    if let Some(d) = parse_visibility_decl(val) {
                        assign(&mut visibility_decl, d, prio);
                    }
                }
                "opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, false) {
                        assign(&mut local_opacity, d, prio);
                    }
                }
                "color" => assign(&mut color_decl, val, prio),
                "fill" => assign(&mut fill_decl, val, prio),
                "stroke" => assign(&mut stroke_decl, val, prio),
                "fill-opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, true) {
                        assign(&mut fill_opacity_decl, d, prio);
                    }
                }
                "stroke-opacity" => {
                    if let Some(d) = parse_opacity_inherit_or(val, true) {
                        assign(&mut stroke_opacity_decl, d, prio);
                    }
                }
                "stroke-width" => {
                    if let Some(d) = parse_stroke_width_decl(val) {
                        assign(&mut stroke_width_decl, d, prio);
                    }
                }
                "paint-order" => {
                    if let Some(d) = parse_paint_order_decl(val) {
                        assign(&mut paint_order_decl, d, prio);
                    }
                }
                "mask" => assign(&mut mask_decl, val, prio),
                "filter" => assign(&mut filter_decl, val, prio),
                "clip-path" => assign(&mut clip_path_decl, val, prio),
                "marker" => {
                    assign(&mut marker_start_decl, val, prio);
                    assign(&mut marker_mid_decl, val, prio);
                    assign(&mut marker_end_decl, val, prio);
                }
                "marker-start" => assign(&mut marker_start_decl, val, prio),
                "marker-mid" => assign(&mut marker_mid_decl, val, prio),
                "marker-end" => assign(&mut marker_end_decl, val, prio),
                _ => {}
            }
        });
    }

    let mut color = inh.color;
    if let Some((c, _)) = color_decl
        && !c.eq_ignore_ascii_case("inherit")
        && !c.eq_ignore_ascii_case("unset")
        && !c.eq_ignore_ascii_case("currentcolor")
    {
        color = Some(c);
    }
    let mut fill = inh.fill;
    let mut fill_is_implicit = inh.fill_is_implicit;
    if let Some((f, _)) = fill_decl
        && !f.eq_ignore_ascii_case("inherit")
        && !f.eq_ignore_ascii_case("unset")
    {
        fill = normalize_paint_opt(f);
        fill_is_implicit = false;
    }
    let mut stroke = inh.stroke;
    if let Some((s, _)) = stroke_decl
        && !s.eq_ignore_ascii_case("inherit")
        && !s.eq_ignore_ascii_case("unset")
    {
        stroke = normalize_paint_opt(s);
    }
    let fill_opacity = match fill_opacity_decl {
        Some((InheritOr::Value(v), _)) => v.clamp(0.0, 1.0),
        Some((InheritOr::Inherit, _)) | None => inh.fill_opacity,
    };
    let stroke_opacity = match stroke_opacity_decl {
        Some((InheritOr::Value(v), _)) => v.clamp(0.0, 1.0),
        Some((InheritOr::Inherit, _)) | None => inh.stroke_opacity,
    };
    let stroke_width = match stroke_width_decl {
        Some((InheritOr::Value(v), _)) => v,
        Some((InheritOr::Inherit, _)) | None => inh.stroke_width,
    };
    let opacity_was_inherit = matches!(local_opacity, Some((InheritOr::Inherit, _)));
    let local_op = match local_opacity {
        Some((InheritOr::Value(v), _)) => v.clamp(0.0, 1.0),
        Some((InheritOr::Inherit, _)) => inh.parent_local_opacity,
        None => 1.0,
    };
    let vis_hidden = match visibility_decl {
        Some((InheritOr::Value(v), _)) => v,
        Some((InheritOr::Inherit, _)) | None => inh.visibility_hidden,
    };
    let stroke_before_fill = match paint_order_decl {
        Some((InheritOr::Value(v), _)) => v,
        Some((InheritOr::Inherit, _)) | None => inh.stroke_before_fill,
    };
    let mask_val = match mask_decl {
        Some((v, _)) => {
            let t = v.trim();
            if t.eq_ignore_ascii_case("inherit") {
                inh.parent_mask
            } else if t.is_empty() || t.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(t)
            }
        }
        None => None,
    };
    let filter_val = match filter_decl {
        Some((v, _)) => {
            let t = v.trim();
            if t.eq_ignore_ascii_case("inherit") {
                inh.parent_filter
            } else if t.is_empty() || t.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(t)
            }
        }
        None => None,
    };
    let clip_path = match clip_path_decl {
        Some((v, _)) => {
            let t = v.trim();
            if t.eq_ignore_ascii_case("inherit") {
                inh.parent_clip_path
            } else if t.is_empty()
                || t.eq_ignore_ascii_case("none")
                || t.eq_ignore_ascii_case("initial")
                || t.eq_ignore_ascii_case("unset")
            {
                None
            } else {
                Some(t)
            }
        }
        None => None,
    };

    let local_anim = node_animates_paint(node, css_rules, paint_keyframes);
    let local_opacity_animated = local_anim.opacity
        || (opacity_was_inherit && inh.parent_local_opacity_animated);
    // An animated opacity channel can reach up to 1.0 during playback regardless of
    // its initial rest value (e.g. `opacity="0.1"` animating `0.1;1;0.1`).
    let eff_local_opacity = if local_opacity_animated {
        1.0
    } else {
        local_op
    };
    let opacity = inh.opacity * eff_local_opacity;
    let fill_opacity_animated = local_anim.fill_opacity
        || match fill_opacity_decl {
            Some((InheritOr::Value(_), _)) => false,
            Some((InheritOr::Inherit, _)) | None => inh.fill_opacity_animated,
        };
    let eff_fill_opacity = if fill_opacity_animated {
        1.0
    } else {
        fill_opacity
    };
    let stroke_opacity_animated = local_anim.stroke_opacity
        || match stroke_opacity_decl {
            Some((InheritOr::Value(_), _)) => false,
            Some((InheritOr::Inherit, _)) | None => inh.stroke_opacity_animated,
        };
    let eff_stroke_opacity = if stroke_opacity_animated {
        1.0
    } else {
        stroke_opacity
    };
    let inherited_sw_anim = match stroke_width_decl {
        Some((InheritOr::Value(_), _)) => false,
        Some((InheritOr::Inherit, _)) | None => inh.stroke_width_animated,
    };
    let node_sw_anim = local_anim.stroke_width || inherited_sw_anim;
    let eff_stroke_width_positive = stroke_width.positive || node_sw_anim;

    let resolve_marker = |decl: Option<(&'a str, CascadePriority)>,
                          inherited: Option<&'a str>|
     -> Option<&'a str> {
        match decl {
            Some((v, _)) => {
                let t = v.trim();
                if t.eq_ignore_ascii_case("inherit") {
                    inherited
                } else if t.is_empty() || t.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(t)
                }
            }
            None => inherited,
        }
    };
    let marker_start = resolve_marker(marker_start_decl, inh.marker_start);
    let marker_mid = resolve_marker(marker_mid_decl, inh.marker_mid);
    let marker_end = resolve_marker(marker_end_decl, inh.marker_end);

    let next_inh = PaintInherit {
        color,
        fill,
        fill_is_implicit,
        stroke,
        fill_opacity,
        fill_opacity_animated,
        stroke_opacity,
        stroke_opacity_animated,
        stroke_width,
        stroke_width_animated: node_sw_anim,
        opacity,
        parent_local_opacity: local_op,
        parent_local_opacity_animated: local_opacity_animated,
        parent_mask: mask_val,
        parent_filter: filter_val,
        parent_clip_path: clip_path,
        marker_start,
        marker_mid,
        marker_end,
        visibility_hidden: vis_hidden,
        stroke_before_fill,
    };

    let mut explicit_inherit_bits = 0u8;
    if color_decl.is_some_and(|(v, _)| v.eq_ignore_ascii_case("inherit") || v.eq_ignore_ascii_case("unset")) {
        explicit_inherit_bits |= IMP_COLOR_BIT;
    }
    if fill_decl.is_some_and(|(v, _)| v.eq_ignore_ascii_case("inherit") || v.eq_ignore_ascii_case("unset")) {
        explicit_inherit_bits |= IMP_FILL_BIT;
    }
    if stroke_decl.is_some_and(|(v, _)| v.eq_ignore_ascii_case("inherit") || v.eq_ignore_ascii_case("unset")) {
        explicit_inherit_bits |= IMP_STROKE_BIT;
    }
    if matches!(fill_opacity_decl, Some((InheritOr::Inherit, _))) {
        explicit_inherit_bits |= IMP_FILL_OPACITY_BIT;
    }
    if matches!(stroke_opacity_decl, Some((InheritOr::Inherit, _))) {
        explicit_inherit_bits |= IMP_STROKE_OPACITY_BIT;
    }
    if matches!(stroke_width_decl, Some((InheritOr::Inherit, _))) {
        explicit_inherit_bits |= IMP_STROKE_WIDTH_BIT;
    }
    if matches!(visibility_decl, Some((InheritOr::Inherit, _))) {
        explicit_inherit_bits |= IMP_VISIBILITY_BIT;
    }
    let stroke_width_inherited = matches!(stroke_width_decl, None | Some((InheritOr::Inherit, _)));

    ResolvedNodePaint {
        display_none: display_none.is_some_and(|(v, _)| v),
        visibility_hidden: vis_hidden,
        local_opacity: local_op,
        opacity_was_inherit,
        local_opacity_animated,
        opacity,
        fill_opacity,
        stroke_opacity,
        eff_fill_opacity,
        eff_stroke_opacity,
        eff_stroke_width_positive,
        mask_val,
        filter_val,
        clip_path,
        animates_fixed_paint: local_anim.fixed_paint,
        explicit_inherit_bits,
        stroke_width_inherited,
        next_inh,
    }
}

fn resolve_mask_type_is_alpha<'a>(
    mask_node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
) -> bool {
    let mut decl: Option<(bool, CascadePriority)> = None;
    let mut assign = |val: bool, prio: CascadePriority| {
        if decl.as_ref().is_none_or(|(_, cur)| prio >= *cur) {
            decl = Some((val, prio));
        }
    };
    if let Some(v) = mask_node.attribute("mask-type") {
        let t = v.trim();
        if t.eq_ignore_ascii_case("alpha") {
            assign(true, CascadePriority::PRESENTATION);
        } else if t.eq_ignore_ascii_case("luminance") {
            assign(false, CascadePriority::PRESENTATION);
        }
    }
    for (rule_idx, rule) in css_rules.iter().enumerate() {
        let Some(spec) = rule_best_specificity(rule, mask_node) else {
            continue;
        };
        if let Some(mt) = rule.mask_type_alpha {
            assign(mt.val, CascadePriority::css(mt.important, spec, rule_idx));
        }
    }
    if let Some(style) = mask_node.attribute("style") {
        let mut decl_idx = 0usize;
        apply_style_decls_with_important(style, |prop, val, important| {
            decl_idx += 1;
            if prop == "mask-type" {
                let prio = CascadePriority::inline(important, decl_idx);
                if val.eq_ignore_ascii_case("alpha") {
                    assign(true, prio);
                } else if val.eq_ignore_ascii_case("luminance") {
                    assign(false, prio);
                }
            }
        });
    }
    decl.is_some_and(|(is_alpha, _)| is_alpha)
}

#[allow(clippy::too_many_arguments)]
fn alpha_mask_subtree_uses_external_current_color<'a>(
    node: roxmltree::Node<'a, 'a>,
    inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    mask_depth: u8,
    dom_depth: u8,
    server_depth: u8,
) -> bool {
    if dom_depth > 128 || server_depth >= 8 {
        return true;
    }
    let tag = node.tag_name().name();
    if is_inert_svg_tag(tag) {
        return false;
    }
    let resolved = resolve_node_paint_state(node, inh, css_rules, paint_keyframes);
    if resolved.display_none || resolved.opacity <= 0.0 {
        return false;
    }
    if resolved.mask_val.is_some_and(|mv| {
        mask_uses_external_current_color(mv, css_rules, paint_keyframes, by_id, mask_depth + 1)
    }) || resolved
        .filter_val
        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
    {
        return true;
    }
    let next_inh = resolved.next_inh;
    if tag == "use" {
        if let Some(href) = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
            .and_then(|h| h.trim().strip_prefix('#'))
            && let Some(&target) = by_id.get(href)
        {
            if target.tag_name().name() == "symbol" {
                let sym_res =
                    resolve_node_paint_state(target, next_inh, css_rules, paint_keyframes);
                if sym_res.display_none || sym_res.opacity <= 0.0 {
                    return false;
                }
                if sym_res.mask_val.is_some_and(|mv| {
                    mask_uses_external_current_color(
                        mv,
                        css_rules,
                        paint_keyframes,
                        by_id,
                        mask_depth + 1,
                    )
                }) || sym_res
                    .filter_val
                    .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
                {
                    return true;
                }
                return target.children().filter(|c| c.is_element()).any(|child| {
                    alpha_mask_subtree_uses_external_current_color(
                        child,
                        sym_res.next_inh,
                        css_rules,
                        paint_keyframes,
                        by_id,
                        mask_depth,
                        dom_depth + 1,
                        server_depth + 1,
                    )
                });
            }
            return alpha_mask_subtree_uses_external_current_color(
                target,
                next_inh,
                css_rules,
                paint_keyframes,
                by_id,
                mask_depth,
                dom_depth + 1,
                server_depth + 1,
            );
        }
        return false;
    }
    if is_rendered_leaf(tag) && !resolved.visibility_hidden {
        for paint_ref in [next_inh.fill, next_inh.stroke].into_iter().flatten() {
            if let Some(mut pid) = parse_paint_url_id(paint_ref) {
                let mut hops = 0u8;
                while hops < 8 {
                    hops += 1;
                    let Some(&pnode) = by_id.get(pid) else {
                        break;
                    };
                    if pnode.tag_name().name() != "pattern" {
                        break;
                    }
                    let p_anc = resolve_ancestor_paint_inherit(pnode, css_rules, paint_keyframes);
                    let p_res = resolve_node_paint_state(pnode, p_anc, css_rules, paint_keyframes);
                    if !p_res.display_none
                        && (p_res.mask_val.is_some_and(|mv| {
                            mask_uses_external_current_color(
                                mv,
                                css_rules,
                                paint_keyframes,
                                by_id,
                                mask_depth + 1,
                            )
                        }) || p_res
                            .filter_val
                            .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
                            || pnode.children().filter(|c| c.is_element()).any(|child| {
                                alpha_mask_subtree_uses_external_current_color(
                                    child,
                                    p_res.next_inh,
                                    css_rules,
                                    paint_keyframes,
                                    by_id,
                                    mask_depth,
                                    dom_depth + 1,
                                    server_depth + 1,
                                )
                            }))
                    {
                        return true;
                    }
                    if pnode.children().any(|c| c.is_element()) {
                        break;
                    }
                    let Some(next_id) = pnode
                        .attribute("href")
                        .or_else(|| pnode.attribute(("http://www.w3.org/1999/xlink", "href")))
                        .and_then(|h| h.trim().strip_prefix('#'))
                    else {
                        break;
                    };
                    pid = next_id;
                }
            }
        }
    }
    if matches!(tag, "path" | "line" | "polyline" | "polygon") && !resolved.visibility_hidden {
        for marker_ref in [next_inh.marker_start, next_inh.marker_mid, next_inh.marker_end]
            .into_iter()
            .flatten()
        {
            if let Some(id) = parse_url_id(marker_ref)
                && let Some(&marker_node) = by_id.get(id)
                && marker_node.tag_name().name() == "marker"
            {
                let m_anc = resolve_ancestor_paint_inherit(marker_node, css_rules, paint_keyframes);
                let m_res =
                    resolve_node_paint_state(marker_node, m_anc, css_rules, paint_keyframes);
                if !m_res.display_none
                    && (m_res.mask_val.is_some_and(|mv| {
                        mask_uses_external_current_color(
                            mv,
                            css_rules,
                            paint_keyframes,
                            by_id,
                            mask_depth + 1,
                        )
                    }) || m_res
                        .filter_val
                        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
                        || marker_node.children().filter(|c| c.is_element()).any(|child| {
                            alpha_mask_subtree_uses_external_current_color(
                                child,
                                m_res.next_inh,
                                css_rules,
                                paint_keyframes,
                                by_id,
                                mask_depth,
                                dom_depth + 1,
                                server_depth + 1,
                            )
                        }))
                {
                    return true;
                }
            }
        }
    }
    node.children().filter(|c| c.is_element()).any(|child| {
        alpha_mask_subtree_uses_external_current_color(
            child,
            next_inh,
            css_rules,
            paint_keyframes,
            by_id,
            mask_depth,
            dom_depth + 1,
            server_depth,
        )
    })
}

fn mask_uses_external_current_color<'a>(
    mask_val: &str,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    depth: u8,
) -> bool {
    if depth >= 4 {
        return true;
    }
    let Some(id) = parse_url_id(mask_val) else {
        return false;
    };
    let Some(&mask_node) = by_id.get(id) else {
        return false;
    };
    if mask_node.tag_name().name() != "mask" {
        return false;
    }
    let mut anc_inh = resolve_ancestor_paint_inherit(mask_node, css_rules, paint_keyframes);
    anc_inh.opacity = 1.0;
    let resolved = resolve_node_paint_state(mask_node, anc_inh, css_rules, paint_keyframes);
    if let Some(chained) = resolved.mask_val
        && mask_uses_external_current_color(
            chained,
            css_rules,
            paint_keyframes,
            by_id,
            depth + 1,
        )
    {
        return true;
    }
    if resolved
        .filter_val
        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
    {
        return true;
    }
    // Alpha masks only read alpha, never RGB, so direct `currentColor` fills/strokes inside them
    // do not alter masking — but nested luminance masks or filters on descendants still can.
    if resolve_mask_type_is_alpha(mask_node, css_rules) {
        return mask_node.children().filter(|c| c.is_element()).any(|child| {
            alpha_mask_subtree_uses_external_current_color(
                child,
                resolved.next_inh,
                css_rules,
                paint_keyframes,
                by_id,
                depth,
                0,
                depth + 1,
            )
        });
    }
    let mut check = PaintCheck::ClassifyCurrentColor {
        has_cc: false,
        has_fixed: false,
    };
    for child in mask_node.children().filter(|c| c.is_element()) {
        if !inspect_paint_node(
            child,
            resolved.next_inh,
            css_rules,
            paint_keyframes,
            by_id,
            &mut check,
            0,
            depth + 1,
        ) {
            return true;
        }
    }
    matches!(check, PaintCheck::ClassifyCurrentColor { has_cc: true, .. })
}

fn resolve_ancestor_paint_inherit<'a>(
    node: roxmltree::Node<'a, 'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
) -> PaintInherit<'a> {
    let mut chain = Vec::new();
    let mut cur = node.parent_element();
    while let Some(el) = cur {
        chain.push(el);
        cur = el.parent_element();
    }
    chain.reverse();
    let mut inh = PaintInherit::root_default();
    for el in chain {
        inh = resolve_node_paint_state(el, inh, css_rules, paint_keyframes).next_inh;
    }
    inh
}

#[allow(clippy::too_many_arguments)]
fn inspect_marker_ref<'a>(
    marker_val: &str,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    check: &mut PaintCheck,
    dom_depth: u8,
    server_depth: u8,
) -> bool {
    let Some(id) = parse_url_id(marker_val) else {
        return true;
    };
    let Some(&marker_node) = by_id.get(id) else {
        return true;
    };
    if marker_node.tag_name().name() != "marker" {
        return true;
    }
    if server_depth >= 4 {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
                return false;
            }
        }
    }
    let mut anc_inh = resolve_ancestor_paint_inherit(marker_node, css_rules, paint_keyframes);
    anc_inh.opacity = 1.0;
    let resolved = resolve_node_paint_state(marker_node, anc_inh, css_rules, paint_keyframes);
    if resolved.display_none {
        return true;
    }
    if resolved.animates_fixed_paint {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_fixed, .. } => {
                *has_fixed = true;
            }
        }
    }
    if resolved
        .filter_val
        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
    {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
            }
        }
    }
    if resolved.mask_val.is_some_and(|mv| {
        mask_uses_external_current_color(mv, css_rules, paint_keyframes, by_id, server_depth)
    }) {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
            }
        }
    }
    for child in marker_node.children().filter(|c| c.is_element()) {
        if !inspect_paint_node(
            child,
            resolved.next_inh,
            css_rules,
            paint_keyframes,
            by_id,
            check,
            dom_depth + 1,
            server_depth + 1,
        ) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn inspect_paint_node<'a>(
    node: roxmltree::Node<'a, 'a>,
    inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    check: &mut PaintCheck,
    dom_depth: u8,
    server_depth: u8,
) -> bool {
    if dom_depth > 128 {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
                return false;
            }
        }
    }
    let tag = node.tag_name().name();
    if matches!(
        tag,
        "defs"
            | "mask"
            | "clipPath"
            | "pattern"
            | "filter"
            | "marker"
            | "symbol"
            | "title"
            | "desc"
            | "metadata"
            | "style"
            | "script"
            | "linearGradient"
            | "radialGradient"
            | "animate"
            | "animateTransform"
            | "animateMotion"
            | "set"
            | "discard"
    ) {
        return true;
    }

    let opacity_threshold = match check {
        PaintCheck::PureCurrentColor { .. } | PaintCheck::ClassifyCurrentColor { .. } => 0.0,
        PaintCheck::WhiteOnly { .. } | PaintCheck::Monochrome(_) => 0.02,
    };

    let resolved = resolve_node_paint_state(node, inh, css_rules, paint_keyframes);
    if resolved.display_none || resolved.opacity <= opacity_threshold {
        return true;
    }
    if resolved.animates_fixed_paint {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_fixed, .. } => {
                *has_fixed = true;
            }
        }
    }
    if resolved
        .filter_val
        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
    {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
            }
        }
    }
    if resolved.mask_val.is_some_and(|mv| {
        mask_uses_external_current_color(mv, css_rules, paint_keyframes, by_id, server_depth)
    }) {
        match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => return false,
            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                *has_cc = true;
                *has_fixed = true;
            }
        }
    }
    if tag == "image" {
        if resolved.visibility_hidden {
            return true;
        }
        return match check {
            PaintCheck::PureCurrentColor { .. }
            | PaintCheck::WhiteOnly { .. }
            | PaintCheck::Monochrome(_) => false,
            PaintCheck::ClassifyCurrentColor { has_fixed, .. } => {
                *has_fixed = true;
                true
            }
        };
    }
    let next_inh = resolved.next_inh;

    if tag == "use" {
        if server_depth >= 8 {
            match check {
                PaintCheck::PureCurrentColor { .. }
                | PaintCheck::WhiteOnly { .. }
                | PaintCheck::Monochrome(_) => return false,
                PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                    *has_cc = true;
                    *has_fixed = true;
                    return false;
                }
            }
        }
        if let Some(href) = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
            .and_then(|h| h.trim().strip_prefix('#'))
            && let Some(&target) = by_id.get(href) {
                if target.tag_name().name() == "symbol" {
                    let sym_res =
                        resolve_node_paint_state(target, next_inh, css_rules, paint_keyframes);
                    if sym_res.display_none || sym_res.opacity <= opacity_threshold {
                        return true;
                    }
                    if sym_res.animates_fixed_paint {
                        match check {
                            PaintCheck::PureCurrentColor { .. }
                            | PaintCheck::WhiteOnly { .. }
                            | PaintCheck::Monochrome(_) => return false,
                            PaintCheck::ClassifyCurrentColor { has_fixed, .. } => {
                                *has_fixed = true;
                            }
                        }
                    }
                    if sym_res
                        .filter_val
                        .is_some_and(|fv| filter_introduces_color(fv, css_rules, by_id))
                    {
                        match check {
                            PaintCheck::PureCurrentColor { .. }
                            | PaintCheck::WhiteOnly { .. }
                            | PaintCheck::Monochrome(_) => return false,
                            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                                *has_cc = true;
                                *has_fixed = true;
                            }
                        }
                    }
                    if sym_res.mask_val.is_some_and(|mv| {
                        mask_uses_external_current_color(
                            mv,
                            css_rules,
                            paint_keyframes,
                            by_id,
                            server_depth,
                        )
                    }) {
                        match check {
                            PaintCheck::PureCurrentColor { .. }
                            | PaintCheck::WhiteOnly { .. }
                            | PaintCheck::Monochrome(_) => return false,
                            PaintCheck::ClassifyCurrentColor { has_cc, has_fixed } => {
                                *has_cc = true;
                                *has_fixed = true;
                            }
                        }
                    }
                    for child in target.children().filter(|c| c.is_element()) {
                        if !inspect_paint_node(
                            child,
                            sym_res.next_inh,
                            css_rules,
                            paint_keyframes,
                            by_id,
                            check,
                            dom_depth + 1,
                            server_depth + 1,
                        ) {
                            return false;
                        }
                    }
                    return true;
                }
                return inspect_paint_node(
                    target,
                    next_inh,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    check,
                    dom_depth + 1,
                    server_depth + 1,
                );
            }
        return true;
    }

    if is_rendered_leaf(tag) {
        let is_text_container = matches!(tag, "text" | "tspan" | "textPath");
        let check_own_paint = !is_text_container
            || node
                .children()
                .any(|c| c.is_text() && !c.text().unwrap_or("").trim().is_empty())
            || !node.children().any(|c| c.is_element());
        if !resolved.visibility_hidden && check_own_paint {
            if tag != "line"
                && let Some(f) = next_inh.fill
                    && resolved.opacity * resolved.eff_fill_opacity > opacity_threshold
                        && !check_paint_value(
                            Some(node),
                            f,
                            next_inh.color,
                            next_inh.fill_is_implicit,
                            css_rules,
                            paint_keyframes,
                            by_id,
                            check,
                            server_depth,
                        )
                    {
                        return false;
                    }
            if let Some(s) = next_inh.stroke
                && resolved.opacity * resolved.eff_stroke_opacity > opacity_threshold
                    && resolved.eff_stroke_width_positive
                    && !check_paint_value(
                        Some(node),
                        s,
                        next_inh.color,
                        false,
                        css_rules,
                        paint_keyframes,
                        by_id,
                        check,
                        server_depth,
                    )
                {
                    return false;
                }
            if matches!(tag, "path" | "line" | "polyline" | "polygon") {
                for marker_ref in [next_inh.marker_start, next_inh.marker_mid, next_inh.marker_end]
                    .into_iter()
                    .flatten()
                {
                    if !inspect_marker_ref(
                        marker_ref,
                        css_rules,
                        paint_keyframes,
                        by_id,
                        check,
                        dom_depth,
                        server_depth,
                    ) {
                        return false;
                    }
                }
            }
        }
        if is_text_container {
            for child in node.children().filter(|c| c.is_element()) {
                if !inspect_paint_node(
                    child,
                    next_inh,
                    css_rules,
                    paint_keyframes,
                    by_id,
                    check,
                    dom_depth + 1,
                    server_depth,
                ) {
                    return false;
                }
            }
        }
        return true;
    }

    for child in node.children().filter(|c| c.is_element()) {
        if !inspect_paint_node(
            child,
            next_inh,
            css_rules,
            paint_keyframes,
            by_id,
            check,
            dom_depth + 1,
            server_depth,
        ) {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PaintChannel {
    Fill,
    Stroke,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct MixedPaintOp {
    node_idx: usize,
    channel: PaintChannel,
    is_cc: bool,
}

#[allow(dead_code)]
#[derive(Clone)]
struct BakedLeafPaint {
    color: Option<String>,
    fill: Option<String>,
    stroke: Option<String>,
    fill_opacity: f32,
    stroke_opacity: f32,
    stroke_width: Option<String>,
    local_opacity: f32,
}

fn is_inert_container_tag(tag: &str) -> bool {
    matches!(
        tag,
        "defs"
            | "mask"
            | "clipPath"
            | "pattern"
            | "filter"
            | "marker"
            | "symbol"
            | "linearGradient"
            | "radialGradient"
    )
}

fn is_inert_svg_tag(tag: &str) -> bool {
    is_inert_container_tag(tag)
        || matches!(
            tag,
            "title"
                | "desc"
                | "metadata"
                | "style"
                | "script"
                | "animate"
                | "animateTransform"
                | "animateMotion"
                | "set"
                | "discard"
        )
}

fn is_rendered_leaf(tag: &str) -> bool {
    matches!(
        tag,
        "path"
            | "circle"
            | "ellipse"
            | "rect"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "tspan"
            | "textPath"
    )
}

fn parse_paint_url_id(val: &str) -> Option<&str> {
    parse_paint_url_and_fallback(val).map(|(id, _)| id)
}

fn parse_paint_url_and_fallback(val: &str) -> Option<(&str, Option<&str>)> {
    let s = val.trim();
    let rest = s.strip_prefix("url(")?;
    let end = rest.find(')')?;
    let inner = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'');
    let id = inner.strip_prefix('#')?;
    let tail = rest[end + 1..].trim();
    let fallback = (!tail.is_empty()).then_some(tail);
    Some((id, fallback))
}

fn gradient_uses_obb<'a>(
    id: &'a str,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    depth: u8,
) -> bool {
    if depth >= 8 {
        return false;
    }
    let Some(&node) = by_id.get(id) else {
        return false;
    };
    let tag = node.tag_name().name();
    if !matches!(tag, "linearGradient" | "radialGradient") {
        return false;
    }
    if let Some(u) = node.attribute("gradientUnits") {
        return !u.trim().eq_ignore_ascii_case("userSpaceOnUse");
    }
    if let Some(href) = node
        .attribute("href")
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
        .and_then(|h| h.trim().strip_prefix('#'))
    {
        return gradient_uses_obb(href, by_id, depth + 1);
    }
    true
}

/// Parses a simple SVG length attribute into `(value_in_px_or_unit, unit_tag)` where
/// `unit_tag == 0` for absolute/px lengths (converted to CSS px) and `unit_tag == 1` for `%`.
/// Returns `None` for unparseable or font-relative lengths so callers conservatively treat the
/// shape as non-zero-area.
fn parse_simple_length_attr(
    node: roxmltree::Node<'_, '_>,
    attr: &str,
) -> Option<Option<(f32, u8)>> {
    let Some(raw) = node.attribute(attr) else {
        return Some(None);
    };
    let s = raw.trim();
    let (num_str, scale, unit_tag) = if let Some(n) = s.strip_suffix('%') {
        (n, 1.0_f32, 1u8)
    } else if let Some(n) = s.strip_suffix("px") {
        (n, 1.0_f32, 0u8)
    } else if let Some(n) = s.strip_suffix("in") {
        (n, 96.0_f32, 0u8)
    } else if let Some(n) = s.strip_suffix("cm") {
        (n, 96.0_f32 / 2.54_f32, 0u8)
    } else if let Some(n) = s.strip_suffix("mm") {
        (n, 96.0_f32 / 25.4_f32, 0u8)
    } else if let Some(n) = s.strip_suffix("pt") {
        (n, 96.0_f32 / 72.0_f32, 0u8)
    } else if let Some(n) = s.strip_suffix("pc") {
        (n, 16.0_f32, 0u8)
    } else {
        (s, 1.0_f32, 0u8)
    };
    let v = num_str.trim().parse::<f32>().ok().filter(|v| v.is_finite())?;
    Some(Some((v * scale, unit_tag)))
}

fn shape_has_zero_area_obb(node: roxmltree::Node<'_, '_>) -> bool {
    let vp_wh = || -> Option<(f32, f32)> {
        let root = node.document().root_element();
        if let Some(vb) = root.attribute("viewBox") {
            let nums: Vec<f32> = vb
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<f32>().ok())
                .collect();
            if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                return Some((nums[2], nums[3]));
            }
        }
        let w = parse_simple_length_attr(root, "width")
            .flatten()
            .filter(|&(_, u)| u == 0)
            .map(|(v, _)| v)?;
        let h = parse_simple_length_attr(root, "height")
            .flatten()
            .filter(|&(_, u)| u == 0)
            .map(|(v, _)| v)?;
        (w > 0.0 && h > 0.0).then_some((w, h))
    };
    match node.tag_name().name() {
        "line" => {
            let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                parse_simple_length_attr(node, "x1"),
                parse_simple_length_attr(node, "y1"),
                parse_simple_length_attr(node, "x2"),
                parse_simple_length_attr(node, "y2"),
            ) else {
                return false;
            };
            let (x1v, x1u) = x1.unwrap_or((0.0, 0));
            let (y1v, y1u) = y1.unwrap_or((0.0, 0));
            let (x2v, x2u) = x2.unwrap_or((0.0, 0));
            let (y2v, y2u) = y2.unwrap_or((0.0, 0));
            let coords_equal = |av: f32, au: u8, bv: f32, bu: u8, span: Option<f32>| -> bool {
                if (au == bu && (av - bv).abs() <= 1e-6)
                    || (av.abs() <= 1e-6 && bv.abs() <= 1e-6)
                {
                    return true;
                }
                if let Some(s) = span {
                    let a_px = if au == 1 { av * 0.01 * s } else { av };
                    let b_px = if bu == 1 { bv * 0.01 * s } else { bv };
                    return (a_px - b_px).abs() <= 1e-6;
                }
                false
            };
            let vp = if x1u != x2u || y1u != y2u { vp_wh() } else { None };
            let x_eq = coords_equal(x1v, x1u, x2v, x2u, vp.map(|v| v.0));
            let y_eq = coords_equal(y1v, y1u, y2v, y2u, vp.map(|v| v.1));
            x_eq || y_eq
        }
        "rect" => {
            let (Some(w), Some(h)) = (
                parse_simple_length_attr(node, "width"),
                parse_simple_length_attr(node, "height"),
            ) else {
                return false;
            };
            w.map_or(0.0, |(v, _)| v) <= 0.0 || h.map_or(0.0, |(v, _)| v) <= 0.0
        }
        "circle" => {
            let Some(r) = parse_simple_length_attr(node, "r") else {
                return false;
            };
            r.map_or(0.0, |(v, _)| v) <= 0.0
        }
        "ellipse" => {
            let (Some(rx), Some(ry)) = (
                parse_simple_length_attr(node, "rx"),
                parse_simple_length_attr(node, "ry"),
            ) else {
                return false;
            };
            rx.map_or(0.0, |(v, _)| v) <= 0.0 || ry.map_or(0.0, |(v, _)| v) <= 0.0
        }
        "polyline" | "polygon" => {
            let Some(pts) = node.attribute("points") else {
                return true;
            };
            let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut count = 0usize;
            for (x, y) in svgtypes::PointsParser::from(pts) {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                count += 1;
            }
            count < 2 || !min_x.is_finite() || (max_x - min_x) <= 1e-6 || (max_y - min_y) <= 1e-6
        }
        "path" => {
            let Some(d) = node.attribute("d") else {
                return true;
            };
            let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut inc = |x: f64, y: f64| {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            };
            let Some(cmds) = crate::svg_lower::parse_ir_path_cmds(d) else {
                return true;
            };
            for cmd in cmds {
                match cmd {
                    vecanim_ir::IrPathCmd::MoveTo(x, y) | vecanim_ir::IrPathCmd::LineTo(x, y) => {
                        inc(f64::from(x), f64::from(y));
                    }
                    vecanim_ir::IrPathCmd::QuadTo(x1, y1, x, y) => {
                        inc(f64::from(x1), f64::from(y1));
                        inc(f64::from(x), f64::from(y));
                    }
                    vecanim_ir::IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                        inc(f64::from(x1), f64::from(y1));
                        inc(f64::from(x2), f64::from(y2));
                        inc(f64::from(x), f64::from(y));
                    }
                    vecanim_ir::IrPathCmd::Close => {}
                }
            }
            !min_x.is_finite() || (max_x - min_x) <= 1e-6 || (max_y - min_y) <= 1e-6
        }
        _ => false,
    }
}

fn classify_mixed_paint<'a>(
    node: roxmltree::Node<'a, 'a>,
    val: &'a str,
    local_color: Option<&'a str>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
) -> Option<bool> {
    let Some(effective) = resolve_local_paint(val, local_color) else {
        return Some(true);
    };
    if let Some((id, fallback)) = parse_paint_url_and_fallback(effective) {
        if gradient_uses_obb(id, by_id, 0) && shape_has_zero_area_obb(node) {
            return match fallback {
                Some(fb) if !fb.eq_ignore_ascii_case("none") => {
                    Some(resolve_local_paint(fb, local_color).is_none())
                }
                _ => Some(false),
            };
        }
        return match paint_server_current_color_status(
            id,
            css_rules,
            paint_keyframes,
            by_id,
            0,
        ) {
            Some(PaintServerCc::PureCurrentColor) => Some(true),
            Some(PaintServerCc::Fixed) => Some(false),
            Some(PaintServerCc::Mixed) | None => None,
        };
    }
    Some(false)
}

#[allow(dead_code)]
#[derive(Clone)]
struct BakedContainerPaint {
    local_opacity: f32,
    visibility_hidden: bool,
}

#[allow(dead_code)]
struct CollectedMixedDom {
    ops_by_node: std::collections::HashMap<usize, Vec<MixedPaintOp>>,
    baked_leaf: std::collections::HashMap<usize, BakedLeafPaint>,
    baked_container: std::collections::HashMap<usize, BakedContainerPaint>,
    node_local_opacity: std::collections::HashMap<usize, f32>,
    node_ordinal: std::collections::HashMap<usize, usize>,
    node_opacity_animated: std::collections::HashSet<usize>,
    node_has_opacity_inherit: std::collections::HashSet<usize>,
    node_has_mask_or_filter: std::collections::HashSet<usize>,
}

#[allow(dead_code)]
fn simple_leaf_bbox(node: roxmltree::Node<'_, '_>) -> Option<[f32; 4]> {
    if node.attribute("transform").is_some()
        || node
            .attribute("style")
            .is_some_and(|s| s.to_ascii_lowercase().contains("transform"))
    {
        return None;
    }
    let parse_f = |attr: &str, default: f32| -> Option<f32> {
        match node.attribute(attr) {
            None => Some(default),
            Some(v) => {
                let t = v.trim();
                let n = t.strip_suffix("px").unwrap_or(t).trim().parse::<f32>().ok()?;
                n.is_finite().then_some(n)
            }
        }
    };
    if node.attribute("stroke").is_some_and(|s| !s.trim().eq_ignore_ascii_case("none")) {
        return None;
    }
    match node.tag_name().name() {
        "rect" => {
            let x = parse_f("x", 0.0)?;
            let y = parse_f("y", 0.0)?;
            let w = parse_f("width", 0.0)?;
            let h = parse_f("height", 0.0)?;
            (w >= 0.0 && h >= 0.0).then_some([x, y, x + w, y + h])
        }
        "circle" => {
            let cx = parse_f("cx", 0.0)?;
            let cy = parse_f("cy", 0.0)?;
            let r = parse_f("r", 0.0)?;
            (r >= 0.0).then_some([cx - r, cy - r, cx + r, cy + r])
        }
        "ellipse" => {
            let cx = parse_f("cx", 0.0)?;
            let cy = parse_f("cy", 0.0)?;
            let rx = parse_f("rx", 0.0)?;
            let ry = parse_f("ry", 0.0)?;
            (rx >= 0.0 && ry >= 0.0).then_some([cx - rx, cy - ry, cx + rx, cy + ry])
        }
        _ => None,
    }
}

fn children_have_disjoint_simple_bboxes<'a>(
    node: roxmltree::Node<'a, 'a>,
    parent_inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
) -> bool {
    let mut boxes: Vec<[f32; 4]> = Vec::new();
    for child in node.children().filter(|c| c.is_element()) {
        let tag = child.tag_name().name();
        if is_inert_svg_tag(tag) {
            continue;
        }
        let child_res = resolve_node_paint_state(child, parent_inh, css_rules, paint_keyframes);
        if child_res.display_none {
            continue;
        }
        if child_res.next_inh.stroke.is_some() || child_res.filter_val.is_some() {
            return false;
        }
        let Some(b) = simple_leaf_bbox(child) else {
            return false;
        };
        for prev in &boxes {
            if b[0] < prev[2] && b[2] > prev[0] && b[1] < prev[3] && b[3] > prev[1] {
                return false;
            }
        }
        boxes.push(b);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn collect_mixed_paint_dom<'a>(
    node: roxmltree::Node<'a, 'a>,
    inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    by_id: &std::collections::HashMap<&'a str, roxmltree::Node<'a, 'a>>,
    include_zero_opacity: bool,
    under_obb_clip: bool,
    next_ordinal: &mut usize,
    dom: &mut CollectedMixedDom,
    depth: u8,
) -> bool {
    if depth > 128 {
        return false;
    }
    let tag = node.tag_name().name();
    if tag == "image" || tag == "use" || tag == "switch" {
        return false;
    }
    if is_inert_svg_tag(tag) {
        return true;
    }

    let ordinal = *next_ordinal;
    *next_ordinal += 1;
    let id_idx = node.id().get_usize();
    dom.node_ordinal.insert(id_idx, ordinal);

    let resolved = resolve_node_paint_state(node, inh, css_rules, paint_keyframes);
    if resolved.display_none {
        return true;
    }
    if !include_zero_opacity && resolved.opacity <= 0.0 {
        return !under_obb_clip;
    }
    dom.node_local_opacity.insert(id_idx, resolved.local_opacity);
    if resolved.local_opacity_animated {
        dom.node_opacity_animated.insert(id_idx);
    }
    if resolved.opacity_was_inherit {
        dom.node_has_opacity_inherit.insert(id_idx);
    }
    if let Some(fv) = resolved.filter_val
        && filter_introduces_color(fv, css_rules, by_id)
    {
        return false;
    }
    if let Some(mv) = resolved.mask_val
        && mask_uses_external_current_color(mv, css_rules, paint_keyframes, by_id, 0)
    {
        return false;
    }
    let next_inh = resolved.next_inh;
    let has_obb_clip = resolved.clip_path.is_some_and(|cp| {
        clip_path_uses_object_bounding_box(cp, css_rules, paint_keyframes, by_id, 0)
    });
    let has_unsafe_user_clip = resolved.clip_path.is_some()
        && !has_obb_clip
        && (is_rendered_leaf(tag)
            || !children_have_disjoint_simple_bboxes(node, next_inh, css_rules, paint_keyframes));
    if resolved.mask_val.is_some()
        || resolved.filter_val.is_some()
        || has_obb_clip
        || has_unsafe_user_clip
    {
        dom.node_has_mask_or_filter.insert(id_idx);
    }

    if is_rendered_leaf(tag) {
        if subtree_contains_inert_resource(node, 0) {
            return false;
        }
        if matches!(tag, "text" | "tspan" | "textPath")
            && node.children().any(|c| c.is_element())
        {
            return false;
        }
        if resolved.visibility_hidden {
            return !under_obb_clip;
        }
        if matches!(tag, "path" | "line" | "polyline" | "polygon")
            && [next_inh.marker_start, next_inh.marker_mid, next_inh.marker_end]
                .into_iter()
                .flatten()
                .any(|mv| {
                    parse_url_id(mv)
                        .and_then(|id| by_id.get(id))
                        .is_some_and(|n| n.tag_name().name() == "marker")
                })
        {
            return false;
        }
        let fill_op = if tag != "line"
            && let Some(f) = next_inh.fill
            && (include_zero_opacity || resolved.opacity * resolved.eff_fill_opacity > 0.0)
        {
            let Some(is_cc) =
                classify_mixed_paint(node, f, next_inh.color, css_rules, paint_keyframes, by_id)
            else {
                return false;
            };
            Some(MixedPaintOp {
                node_idx: id_idx,
                channel: PaintChannel::Fill,
                is_cc,
            })
        } else {
            None
        };

        let stroke_op = if let Some(s) = next_inh.stroke
            && (include_zero_opacity || resolved.eff_stroke_width_positive)
            && (include_zero_opacity || resolved.opacity * resolved.eff_stroke_opacity > 0.0)
        {
            let Some(is_cc) =
                classify_mixed_paint(node, s, next_inh.color, css_rules, paint_keyframes, by_id)
            else {
                return false;
            };
            Some(MixedPaintOp {
                node_idx: id_idx,
                channel: PaintChannel::Stroke,
                is_cc,
            })
        } else {
            None
        };

        let mut leaf_ops = Vec::with_capacity(2);
        if next_inh.stroke_before_fill {
            if let Some(op) = stroke_op {
                leaf_ops.push(op);
            }
            if let Some(op) = fill_op {
                leaf_ops.push(op);
            }
        } else {
            if let Some(op) = fill_op {
                leaf_ops.push(op);
            }
            if let Some(op) = stroke_op {
                leaf_ops.push(op);
            }
        }
        if !leaf_ops.is_empty() {
            let inherited_font_rel_sw = resolved.stroke_width_inherited
                && stroke_width_is_font_relative(next_inh.stroke_width.raw);
            if inherited_font_rel_sw
                && css_rules
                    .iter()
                    .any(|r| r.stroke_width.is_some_and(|v| v.important))
            {
                return false;
            }
            dom.ops_by_node.insert(id_idx, leaf_ops);
            dom.baked_leaf.insert(
                id_idx,
                BakedLeafPaint {
                    color: next_inh.color.map(str::to_owned),
                    fill: next_inh.fill.map(str::to_owned),
                    stroke: next_inh.stroke.map(str::to_owned),
                    fill_opacity: resolved.fill_opacity,
                    stroke_opacity: resolved.stroke_opacity,
                    stroke_width: (!inherited_font_rel_sw)
                        .then(|| next_inh.stroke_width.raw.to_owned()),
                    local_opacity: resolved.local_opacity,
                },
            );
        } else if under_obb_clip {
            return false;
        }
        return true;
    }

    dom.baked_container.insert(
        id_idx,
        BakedContainerPaint {
            local_opacity: resolved.local_opacity,
            visibility_hidden: resolved.visibility_hidden,
        },
    );

    let has_obb_mask = resolved.mask_val.is_some_and(|mv| {
        parse_url_id(mv)
            .and_then(|id| by_id.get(id))
            .is_some_and(|mnode| {
                mnode.tag_name().name() == "mask"
                    && (!mnode
                        .attribute("maskUnits")
                        .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"))
                        || mnode
                            .attribute("maskContentUnits")
                            .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox")))
            })
    });
    let has_obb_filter = resolved.filter_val.is_some_and(|fv| {
        parse_url_id(fv)
            .and_then(|id| by_id.get(id))
            .is_some_and(|fnode| {
                fnode.tag_name().name() == "filter"
                    && (!fnode
                        .attribute("filterUnits")
                        .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"))
                        || fnode
                            .attribute("primitiveUnits")
                            .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox")))
            })
    });
    let child_under_obb_clip = under_obb_clip || has_obb_clip || has_obb_mask || has_obb_filter;
    for child in node.children().filter(|c| c.is_element()) {
        if !collect_mixed_paint_dom(
            child,
            next_inh,
            css_rules,
            paint_keyframes,
            by_id,
            include_zero_opacity,
            child_under_obb_clip,
            next_ordinal,
            dom,
            depth + 1,
        ) {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
fn collect_inert_important_overrides<'a>(
    node: roxmltree::Node<'a, 'a>,
    inh: PaintInherit<'a>,
    css_rules: &[PaintCssRule<'a>],
    paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
    in_inert_defs: bool,
    anc_imp: u8,
    out: &mut std::collections::HashMap<usize, Vec<(&'static str, String)>>,
    depth: u8,
) {
    const IMP_COLOR: u8 = 1 << 0;
    const IMP_FILL: u8 = 1 << 1;
    const IMP_STROKE: u8 = 1 << 2;
    const IMP_FILL_OPACITY: u8 = 1 << 3;
    const IMP_STROKE_OPACITY: u8 = 1 << 4;
    const IMP_STROKE_WIDTH: u8 = 1 << 5;
    const IMP_VISIBILITY: u8 = 1 << 6;

    if depth > 128 || !node.is_element() {
        return;
    }
    let tag = node.tag_name().name();
    if matches!(
        tag,
        "style"
            | "script"
            | "title"
            | "desc"
            | "metadata"
            | "animate"
            | "animateTransform"
            | "animateMotion"
            | "set"
            | "discard"
    ) {
        return;
    }
    let resolved = resolve_node_paint_state(node, inh, css_rules, paint_keyframes);
    let is_inert_node = in_inert_defs || is_inert_container_tag(tag);
    let mut imp_color = false;
    let mut imp_fill = false;
    let mut imp_stroke = false;
    let mut imp_fill_opacity = false;
    let mut imp_stroke_opacity = false;
    let mut imp_stroke_width = false;
    let mut imp_opacity = false;
    let mut imp_visibility = false;
    let mut imp_display = false;
    for rule in css_rules {
        if rule_best_specificity(rule, node).is_none() {
            continue;
        }
        imp_color |= rule.color.is_some_and(|v| v.important);
        imp_fill |= rule.fill.is_some_and(|v| v.important);
        imp_stroke |= rule.stroke.is_some_and(|v| v.important);
        imp_fill_opacity |= rule.fill_opacity.is_some_and(|v| v.important);
        imp_stroke_opacity |= rule.stroke_opacity.is_some_and(|v| v.important);
        imp_stroke_width |= rule.stroke_width.is_some_and(|v| v.important);
        imp_opacity |= rule.opacity.is_some_and(|v| v.important);
        imp_visibility |= rule.visibility_hidden.is_some_and(|v| v.important);
        imp_display |= rule.display_none.is_some_and(|v| v.important);
    }
    let next_anc_imp = if is_inert_node {
        // When entering an inert container (`<defs>`, `<mask>`, etc.), bake any ancestor
        // `!important` inheritable paint properties onto this boundary node so stripping
        // `!important` from `<style>` does not revert inherited values inside the resource.
        if !in_inert_defs && anc_imp != 0 {
            imp_color |= (anc_imp & IMP_COLOR) != 0;
            imp_fill |= (anc_imp & IMP_FILL) != 0;
            imp_stroke |= (anc_imp & IMP_STROKE) != 0;
            imp_fill_opacity |= (anc_imp & IMP_FILL_OPACITY) != 0;
            imp_stroke_opacity |= (anc_imp & IMP_STROKE_OPACITY) != 0;
            imp_stroke_width |= (anc_imp & IMP_STROKE_WIDTH) != 0;
            imp_visibility |= (anc_imp & IMP_VISIBILITY) != 0;
        }
        let mut overrides = Vec::new();
        let bake_anc_boundary = |imp_mask: u8| !in_inert_defs && (anc_imp & imp_mask) != 0;
        if imp_color {
            let val = if !bake_anc_boundary(IMP_COLOR)
                && (resolved.explicit_inherit_bits & IMP_COLOR_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved
                    .next_inh
                    .color
                    .unwrap_or("currentColor")
                    .to_owned()
            };
            overrides.push(("color", val));
        }
        if imp_fill {
            let val = if !bake_anc_boundary(IMP_FILL)
                && (resolved.explicit_inherit_bits & IMP_FILL_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved.next_inh.fill.unwrap_or("none").to_owned()
            };
            overrides.push(("fill", val));
        }
        if imp_stroke {
            let val = if !bake_anc_boundary(IMP_STROKE)
                && (resolved.explicit_inherit_bits & IMP_STROKE_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved.next_inh.stroke.unwrap_or("none").to_owned()
            };
            overrides.push(("stroke", val));
        }
        if imp_fill_opacity {
            let val = if !bake_anc_boundary(IMP_FILL_OPACITY)
                && (resolved.explicit_inherit_bits & IMP_FILL_OPACITY_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved.next_inh.fill_opacity.to_string()
            };
            overrides.push(("fill-opacity", val));
        }
        if imp_stroke_opacity {
            let val = if !bake_anc_boundary(IMP_STROKE_OPACITY)
                && (resolved.explicit_inherit_bits & IMP_STROKE_OPACITY_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved.next_inh.stroke_opacity.to_string()
            };
            overrides.push(("stroke-opacity", val));
        }
        if imp_stroke_width {
            let val = if !bake_anc_boundary(IMP_STROKE_WIDTH)
                && (resolved.explicit_inherit_bits & IMP_STROKE_WIDTH_BIT) != 0
            {
                "inherit".to_owned()
            } else {
                resolved.next_inh.stroke_width.raw.to_owned()
            };
            overrides.push(("stroke-width", val));
        }
        if imp_opacity {
            overrides.push(("opacity", resolved.local_opacity.to_string()));
        }
        if imp_visibility {
            let val = if !bake_anc_boundary(IMP_VISIBILITY)
                && (resolved.explicit_inherit_bits & IMP_VISIBILITY_BIT) != 0
            {
                "inherit"
            } else if resolved.visibility_hidden {
                "hidden"
            } else {
                "visible"
            };
            overrides.push(("visibility", val.to_owned()));
        }
        if imp_display {
            overrides.push((
                "display",
                if resolved.display_none {
                    "none"
                } else {
                    "inline"
                }
                .to_owned(),
            ));
        }
        if !overrides.is_empty() {
            out.insert(node.id().get_usize(), overrides);
        }
        0
    } else {
        let mut bits = anc_imp;
        if imp_color {
            bits |= IMP_COLOR;
        }
        if imp_fill {
            bits |= IMP_FILL;
        }
        if imp_stroke {
            bits |= IMP_STROKE;
        }
        if imp_fill_opacity {
            bits |= IMP_FILL_OPACITY;
        }
        if imp_stroke_opacity {
            bits |= IMP_STROKE_OPACITY;
        }
        if imp_stroke_width {
            bits |= IMP_STROKE_WIDTH;
        }
        if imp_visibility {
            bits |= IMP_VISIBILITY;
        }
        bits
    };
    for child in node.children().filter(|c| c.is_element()) {
        collect_inert_important_overrides(
            child,
            resolved.next_inh,
            css_rules,
            paint_keyframes,
            is_inert_node,
            next_anc_imp,
            out,
            depth + 1,
        );
    }
}

pub(crate) fn push_xml_escaped(out: &mut String, text: &str, escape_quotes: bool) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if escape_quotes => out.push_str("&quot;"),
            '\t' if escape_quotes => out.push_str("&#x9;"),
            '\n' if escape_quotes => out.push_str("&#xA;"),
            '\r' if escape_quotes => out.push_str("&#xD;"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn write_element_namespaces(
    out: &mut String,
    node: roxmltree::Node<'_, '_>,
    is_root: bool,
) {
    let parent = if is_root {
        None
    } else {
        node.parent_element()
    };
    for ns in node.namespaces() {
        if ns.name() == Some("xml") {
            continue;
        }
        if let Some(p) = parent
            && p.namespaces()
                .any(|p_ns| p_ns.name() == ns.name() && p_ns.uri() == ns.uri())
        {
            continue;
        }
        match ns.name() {
            None => {
                out.push_str(" xmlns=\"");
                push_xml_escaped(out, ns.uri(), true);
                out.push('"');
            }
            Some(prefix) => {
                out.push_str(" xmlns:");
                out.push_str(prefix);
                out.push_str("=\"");
                push_xml_escaped(out, ns.uri(), true);
                out.push('"');
            }
        }
    }
}

pub(crate) fn write_attr_qname(
    out: &mut String,
    node: roxmltree::Node<'_, '_>,
    attr: &roxmltree::Attribute<'_, '_>,
) {
    if let Some(ns) = attr.namespace() {
        if let Some(prefix) = node.lookup_prefix(ns) {
            out.push_str(prefix);
            out.push(':');
        } else if ns == "http://www.w3.org/1999/xlink" {
            out.push_str("xlink:");
        } else if ns == "http://www.w3.org/XML/1998/namespace" {
            out.push_str("xml:");
        }
    }
    out.push_str(attr.name());
}

pub(crate) fn write_elem_qname(out: &mut String, node: roxmltree::Node<'_, '_>) {
    if let Some(ns) = node.tag_name().namespace() {
        let is_default = node
            .namespaces()
            .any(|n| n.name().is_none() && n.uri() == ns);
        if !is_default
            && let Some(prefix) = node.lookup_prefix(ns)
        {
            out.push_str(prefix);
            out.push(':');
        }
    }
    out.push_str(node.tag_name().name());
}

/// Filters an inline `style="..."` declaration list, dropping properties that
/// are about to be explicitly overridden or muted so locked `usvg 0.48.1`
/// (which keeps the first `!important` declaration) never blocks the override.
#[allow(dead_code, clippy::too_many_arguments)]
fn filter_inline_style(
    raw: &str,
    drop_fill: bool,
    drop_stroke: bool,
    drop_opacity: bool,
    drop_baked: bool,
    keep_stroke_width: bool,
    drop_container: bool,
    drop_extra_props: &[(&str, String)],
) -> String {
    let mut out = String::with_capacity(raw.len());
    for decl in parse_css_decls(raw) {
        let prop = decl.name.as_str();
        if (drop_fill && prop.eq_ignore_ascii_case("fill"))
            || (drop_stroke && prop.eq_ignore_ascii_case("stroke"))
            || (drop_opacity && prop.eq_ignore_ascii_case("opacity"))
            || (drop_baked
                && is_baked_style_prop(prop)
                && !(keep_stroke_width && prop.eq_ignore_ascii_case("stroke-width")))
            || (drop_container
                && (prop.eq_ignore_ascii_case("opacity")
                    || prop.eq_ignore_ascii_case("visibility")
                    || prop.eq_ignore_ascii_case("display")))
            || drop_extra_props
                .iter()
                .any(|(p, _)| prop.eq_ignore_ascii_case(p))
        {
            continue;
        }
        out.push_str(decl.raw);
        out.push(';');
    }
    out
}

/// Removes `!important` strictly from the baked paint/visibility/opacity
/// declarations inside `<style>` blocks when serializing split layers so inline
/// overrides take effect under locked `usvg 0.48.1`, while preserving
/// `!important` on unrelated declarations (such as `stop-color`) and never
/// touching CSS comments or quoted strings.
#[allow(dead_code)]
fn strip_important_from_style_text(css: &str) -> String {
    strip_important_from_style_text_for(css, is_baked_style_prop)
}

/// Tree node representing an isolated compositing hierarchy for a mixed
/// `currentColor` + fixed-color SVG.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LayerTopologyNode {
    /// Leaf raster layer indexed into `SplitMixedFrame::leaves`.
    Leaf(usize),
    /// Isolated compositing group whose opacity is indexed into
    /// `SplitMixedFrame::group_opacities`.
    Group {
        group_idx: usize,
        children: Vec<LayerTopologyNode>,
    },
}

/// Result of splitting a single mixed `currentColor` + fixed-color SVG into
/// painter's-order raster leaves and isolated opacity compositing groups.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct SplitMixedFrame {
    pub topology: Vec<LayerTopologyNode>,
    pub leaves: Vec<(bool, String)>,
    pub group_opacities: Vec<f32>,
}

/// Uniform split representation for every sampled frame of a mixed animated SVG.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct SplitMixedAnimationFrames {
    pub topology: Vec<LayerTopologyNode>,
    pub leaf_tints: Vec<bool>,
    /// `per_leaf_frames[leaf_idx][frame_idx]`.
    pub per_leaf_frames: Vec<Vec<String>>,
    /// `per_frame_group_opacities[frame_idx][group_idx]`.
    pub per_frame_group_opacities: Vec<Vec<f32>>,
}

#[allow(dead_code)]
enum TreeBuildItem {
    Leaf {
        is_cc: bool,
        ops: Vec<MixedPaintOp>,
        stripped_opacity_nodes: std::collections::HashSet<usize>,
    },
    Group {
        opacity: f32,
        children: Vec<TreeBuildItem>,
    },
}

#[allow(dead_code)]
fn subtree_paint_classes(
    node: roxmltree::Node<'_, '_>,
    dom: &CollectedMixedDom,
    cache: &mut std::collections::HashMap<usize, (bool, bool)>,
    depth: usize,
) -> (bool, bool) {
    if depth > 128 || !node.is_element() || is_inert_svg_tag(node.tag_name().name()) {
        return (false, false);
    }
    let idx = node.id().get_usize();
    if !dom.node_local_opacity.contains_key(&idx) {
        return (false, false);
    }
    if let Some(&res) = cache.get(&idx) {
        return res;
    }
    let mut has_cc = false;
    let mut has_fixed = false;
    if let Some(ops) = dom.ops_by_node.get(&idx) {
        for op in ops {
            if op.is_cc {
                has_cc = true;
            } else {
                has_fixed = true;
            }
        }
    }
    for child in node.children().filter(|c| c.is_element()) {
        let (cc, fx) = subtree_paint_classes(child, dom, cache, depth + 1);
        has_cc |= cc;
        has_fixed |= fx;
    }
    cache.insert(idx, (has_cc, has_fixed));
    (has_cc, has_fixed)
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn build_mixed_layer_tree(
    node: roxmltree::Node<'_, '_>,
    dom: &CollectedMixedDom,
    classes: &std::collections::HashMap<usize, (bool, bool)>,
    forced_group_ordinals: &std::collections::HashSet<usize>,
    include_zero_opacity: bool,
    stripped_ancestors: &std::collections::HashSet<usize>,
    out_items: &mut Vec<TreeBuildItem>,
) -> bool {
    if !node.is_element() {
        return true;
    }
    let tag = node.tag_name().name();
    if is_inert_svg_tag(tag) {
        return true;
    }
    let idx = node.id().get_usize();
    let (has_cc, has_fixed) = classes.get(&idx).copied().unwrap_or((false, false));
    if !has_cc && !has_fixed {
        return true;
    }

    let local_op = dom.node_local_opacity.get(&idx).copied().unwrap_or(1.0);
    let ordinal = dom.node_ordinal.get(&idx).copied().unwrap_or(usize::MAX);
    let spans_both = has_cc && has_fixed;
    if spans_both && dom.node_has_mask_or_filter.contains(&idx) {
        // Cannot split a node with an active `<mask>` or `<filter>` across
        // separate raster leaves without changing compositing/filter order.
        return false;
    }
    let needs_group = spans_both
        && (local_op < 1.0 - 1e-4
            || forced_group_ordinals.contains(&ordinal)
            || (include_zero_opacity && dom.node_opacity_animated.contains(&idx)));

    if needs_group {
        let mut next_stripped = stripped_ancestors.clone();
        next_stripped.insert(idx);
        let mut group_children = Vec::new();
        if is_rendered_leaf(tag) {
            if let Some(ops) = dom.ops_by_node.get(&idx) {
                for &op in ops {
                    if let Some(TreeBuildItem::Leaf {
                        is_cc,
                        ops: last_ops,
                        ..
                    }) = group_children.last_mut()
                        && *is_cc == op.is_cc
                    {
                        last_ops.push(op);
                    } else {
                        group_children.push(TreeBuildItem::Leaf {
                            is_cc: op.is_cc,
                            ops: vec![op],
                            stripped_opacity_nodes: next_stripped.clone(),
                        });
                    }
                }
            }
        } else {
            for child in node.children().filter(|c| c.is_element()) {
                if !build_mixed_layer_tree(
                    child,
                    dom,
                    classes,
                    forced_group_ordinals,
                    include_zero_opacity,
                    &next_stripped,
                    &mut group_children,
                ) {
                    return false;
                }
            }
        }
        if !group_children.is_empty() {
            out_items.push(TreeBuildItem::Group {
                opacity: local_op,
                children: group_children,
            });
        }
        return true;
    }

    if is_rendered_leaf(tag) {
        if let Some(ops) = dom.ops_by_node.get(&idx) {
            for &op in ops {
                if let Some(TreeBuildItem::Leaf {
                    is_cc,
                    ops: last_ops,
                    stripped_opacity_nodes,
                }) = out_items.last_mut()
                    && *is_cc == op.is_cc
                    && stripped_opacity_nodes == stripped_ancestors
                {
                    last_ops.push(op);
                } else {
                    out_items.push(TreeBuildItem::Leaf {
                        is_cc: op.is_cc,
                        ops: vec![op],
                        stripped_opacity_nodes: stripped_ancestors.clone(),
                    });
                }
            }
        }
        return true;
    }

    for child in node.children().filter(|c| c.is_element()) {
        if !build_mixed_layer_tree(
            child,
            dom,
            classes,
            forced_group_ordinals,
            include_zero_opacity,
            stripped_ancestors,
            out_items,
        ) {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
fn count_tree_leaves(items: &[TreeBuildItem]) -> usize {
    let mut n = 0;
    for item in items {
        match item {
            TreeBuildItem::Leaf { .. } => n += 1,
            TreeBuildItem::Group { children, .. } => n += count_tree_leaves(children),
        }
    }
    n
}

fn subtree_contains_inert_resource(node: roxmltree::Node<'_, '_>, depth: usize) -> bool {
    if depth > 128 {
        return false;
    }
    for child in node.children().filter(|c| c.is_element()) {
        let tag = child.tag_name().name();
        if is_inert_container_tag(tag) || tag == "style" {
            return true;
        }
        if subtree_contains_inert_resource(child, depth + 1) {
            return true;
        }
    }
    false
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn write_filtered_svg_node(
    out: &mut String,
    node: roxmltree::Node<'_, '_>,
    active_ops: &std::collections::HashSet<(usize, PaintChannel)>,
    stripped_opacity_nodes: &std::collections::HashSet<usize>,
    dom: &CollectedMixedDom,
    baked_inert: &std::collections::HashMap<usize, Vec<(&'static str, String)>>,
    strip_style_important: bool,
    bake_resolved_paint: bool,
    keep_inactive_siblings: bool,
    in_inert_defs: bool,
    is_root: bool,
    depth: usize,
) {
    if depth > 128 {
        return;
    }
    if !node.is_element() {
        if node.is_text()
            && let Some(text) = node.text()
        {
            push_xml_escaped(out, text, false);
        }
        return;
    }

    let tag = node.tag_name().name();
    let is_inert_node = in_inert_defs || is_inert_container_tag(tag) || tag == "style";

    let id_idx = node.id().get_usize();
    let skipped_non_inert = !is_inert_node
        && !is_root
        && !dom.node_local_opacity.contains_key(&id_idx)
        && !subtree_contains_inert_resource(node, 0);
    if skipped_non_inert && !keep_inactive_siblings {
        return;
    }
    let (mute_fill, mute_stroke, is_kept_leaf, is_hidden_stub) = if skipped_non_inert {
        (true, true, false, true)
    } else if !is_inert_node && is_rendered_leaf(tag) {
        let keep_fill = active_ops.contains(&(id_idx, PaintChannel::Fill));
        let keep_stroke = active_ops.contains(&(id_idx, PaintChannel::Stroke));
        if !keep_fill && !keep_stroke {
            if !keep_inactive_siblings {
                return;
            }
            (true, true, false, true)
        } else {
            (!keep_fill, !keep_stroke, true, false)
        }
    } else {
        (false, false, false, false)
    };
    let strip_opacity = !is_inert_node && !is_hidden_stub && stripped_opacity_nodes.contains(&id_idx);
    let baked = if is_kept_leaf && bake_resolved_paint {
        dom.baked_leaf.get(&id_idx)
    } else {
        None
    };
    let baked_container = if !is_inert_node && !is_kept_leaf && !is_hidden_stub && bake_resolved_paint
    {
        dom.baked_container.get(&id_idx)
    } else {
        None
    };
    let inert_overrides: &[(&str, String)] = if is_inert_node {
        baked_inert.get(&id_idx).map_or(&[], Vec::as_slice)
    } else {
        &[]
    };
    let bake_inherited_opacity = !is_inert_node
        && !is_hidden_stub
        && !strip_opacity
        && baked.is_none()
        && baked_container.is_none()
        && dom.node_has_opacity_inherit.contains(&id_idx)
        && node
            .parent_element()
            .is_some_and(|p| stripped_opacity_nodes.contains(&p.id().get_usize()));

    out.push('<');
    write_elem_qname(out, node);
    write_element_namespaces(out, node, is_root);

    let needs_style_override = mute_fill
        || mute_stroke
        || strip_opacity
        || is_hidden_stub
        || baked.is_some()
        || baked_container.is_some()
        || !inert_overrides.is_empty()
        || bake_inherited_opacity;
    let mut style_override = String::new();
    if is_hidden_stub {
        style_override.push_str("display:none;visibility:hidden;fill:none;stroke:none;");
    } else if !inert_overrides.is_empty() {
        for (prop, val) in inert_overrides {
            style_override.push_str(prop);
            style_override.push(':');
            style_override.push_str(val);
            style_override.push(';');
        }
    } else if let Some(b) = baked {
        if let Some(c) = &b.color {
            style_override.push_str("color:");
            style_override.push_str(c);
            style_override.push(';');
        }
        if mute_fill {
            style_override.push_str("fill:none;");
        } else if let Some(f) = &b.fill {
            style_override.push_str("fill:");
            style_override.push_str(f);
            style_override.push_str(&format!(";fill-opacity:{};", b.fill_opacity));
        }
        if mute_stroke {
            style_override.push_str("stroke:none;");
        } else if let Some(s) = &b.stroke {
            style_override.push_str("stroke:");
            style_override.push_str(s);
            style_override.push_str(&format!(";stroke-opacity:{};", b.stroke_opacity));
            if let Some(ref sw) = b.stroke_width {
                style_override.push_str("stroke-width:");
                style_override.push_str(sw);
                style_override.push(';');
            }
        }
        if strip_opacity {
            style_override.push_str("opacity:1;");
        } else {
            style_override.push_str(&format!("opacity:{};", b.local_opacity));
        }
        style_override.push_str("visibility:visible;display:inline;");
    } else if let Some(c) = baked_container {
        if strip_opacity {
            style_override.push_str("opacity:1;");
        } else {
            style_override.push_str(&format!("opacity:{};", c.local_opacity));
        }
        if c.visibility_hidden {
            style_override.push_str("visibility:hidden;");
        } else {
            style_override.push_str("visibility:visible;");
        }
        style_override.push_str("display:inline;");
    } else {
        if mute_fill {
            style_override.push_str("fill:none;");
        }
        if mute_stroke {
            style_override.push_str("stroke:none;");
        }
        if strip_opacity {
            style_override.push_str("opacity:1;");
        } else if bake_inherited_opacity {
            let op = dom.node_local_opacity.get(&id_idx).copied().unwrap_or(1.0);
            style_override.push_str(&format!("opacity:{op};"));
        }
    }

    let drop_opacity = strip_opacity || bake_inherited_opacity;
    let mut had_style = false;
    // Preserve all original XML attributes verbatim so attribute selectors (e.g.
    // `rect[stroke]`, `circle[fill] + rect`) match identically; apply all overrides
    // exclusively through inline `style="..."` which outranks XML presentation attrs.
    for attr in node.attributes() {
        let name = attr.name();
        out.push(' ');
        write_attr_qname(out, node, &attr);
        out.push_str("=\"");
        if attr.namespace().is_none() && name.eq_ignore_ascii_case("style") && needs_style_override {
            had_style = true;
            let cleaned = filter_inline_style(
                attr.value(),
                mute_fill,
                mute_stroke,
                drop_opacity,
                baked.is_some() || is_hidden_stub,
                !is_hidden_stub && baked.is_some_and(|b| b.stroke_width.is_none()),
                baked_container.is_some(),
                inert_overrides,
            );
            push_xml_escaped(out, &cleaned, true);
            push_xml_escaped(out, &style_override, true);
        } else {
            push_xml_escaped(out, attr.value(), true);
        }
        out.push('"');
    }
    if !had_style && needs_style_override {
        out.push_str(" style=\"");
        push_xml_escaped(out, &style_override, true);
        out.push('"');
    }

    if is_hidden_stub {
        out.push_str("/>");
        return;
    }

    if tag == "style" && strip_style_important {
        let combined: String = node
            .children()
            .filter(|c| c.is_text())
            .filter_map(|c| c.text())
            .collect();
        if combined.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        let stripped = strip_important_from_style_text(&combined);
        push_xml_escaped(out, &stripped, false);
        out.push_str("</");
        write_elem_qname(out, node);
        out.push('>');
        return;
    }

    let has_children = node.children().any(|c| c.is_element() || c.is_text());
    if !has_children {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for child in node.children() {
        write_filtered_svg_node(
            out,
            child,
            active_ops,
            stripped_opacity_nodes,
            dom,
            baked_inert,
            strip_style_important,
            bake_resolved_paint,
            keep_inactive_siblings,
            is_inert_node,
            false,
            depth + 1,
        );
    }
    out.push_str("</");
    write_elem_qname(out, node);
    out.push('>');
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn emit_tree_items(
    items: &[TreeBuildItem],
    root: roxmltree::Node<'_, '_>,
    resolved_len: usize,
    dom: &CollectedMixedDom,
    baked_inert: &std::collections::HashMap<usize, Vec<(&'static str, String)>>,
    strip_style_important: bool,
    bake_resolved_paint: bool,
    keep_inactive_siblings: bool,
    leaves: &mut Vec<(bool, String)>,
    group_opacities: &mut Vec<f32>,
) -> Vec<LayerTopologyNode> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            TreeBuildItem::Leaf {
                is_cc,
                ops,
                stripped_opacity_nodes,
            } => {
                let active_ops: std::collections::HashSet<(usize, PaintChannel)> = ops
                    .iter()
                    .map(|op| (op.node_idx, op.channel))
                    .collect();
                let mut svg = String::with_capacity(resolved_len);
                write_filtered_svg_node(
                    &mut svg,
                    root,
                    &active_ops,
                    stripped_opacity_nodes,
                    dom,
                    baked_inert,
                    strip_style_important,
                    bake_resolved_paint,
                    keep_inactive_siblings,
                    false,
                    true,
                    0,
                );
                let leaf_idx = leaves.len();
                leaves.push((*is_cc, svg));
                out.push(LayerTopologyNode::Leaf(leaf_idx));
            }
            TreeBuildItem::Group { opacity, children } => {
                let group_idx = group_opacities.len();
                group_opacities.push(*opacity);
                let child_nodes = emit_tree_items(
                    children,
                    root,
                    resolved_len,
                    dom,
                    baked_inert,
                    strip_style_important,
                    bake_resolved_paint,
                    keep_inactive_siblings,
                    leaves,
                    group_opacities,
                );
                out.push(LayerTopologyNode::Group {
                    group_idx,
                    children: child_nodes,
                });
            }
        }
    }
    out
}

/// Collects DFS ordinals of rendered/container elements whose local opacity is
/// `< 0.995` or animated, so animated frames and rest poses share identical
/// isolated `Group` topology across all frames.
#[allow(dead_code)]
pub(crate) fn collect_translucent_group_ordinals(
    markup: &str,
    include_animated: bool,
) -> std::collections::HashSet<usize> {
    let mut out = std::collections::HashSet::new();
    let resolved = resolve_css_var_fallbacks(markup);
    let Ok(doc) = roxmltree::Document::parse(&resolved) else {
        return out;
    };
    let style_texts = collect_style_texts(&doc);
    let css_rules = parse_paint_css(&style_texts);
    let mut ord = 0usize;
    fn walk<'a>(
        node: roxmltree::Node<'a, 'a>,
        inh: PaintInherit<'a>,
        css_rules: &[PaintCssRule<'a>],
        paint_keyframes: &std::collections::HashMap<String, PaintAnim>,
        include_animated: bool,
        ord: &mut usize,
        out: &mut std::collections::HashSet<usize>,
        depth: u8,
    ) {
        if depth > 128 || !node.is_element() || is_inert_svg_tag(node.tag_name().name()) {
            return;
        }
        let my_ord = *ord;
        *ord += 1;
        let resolved = resolve_node_paint_state(node, inh, css_rules, paint_keyframes);
        if resolved.display_none {
            return;
        }
        if resolved.local_opacity < 1.0 - 1e-4
            || (include_animated && resolved.local_opacity_animated)
        {
            out.insert(my_ord);
        }
        for child in node.children().filter(|c| c.is_element()) {
            walk(
                child,
                resolved.next_inh,
                css_rules,
                paint_keyframes,
                include_animated,
                ord,
                out,
                depth + 1,
            );
        }
    }
    walk(
        doc.root_element(),
        PaintInherit::root_default(),
        &css_rules.rules,
        &css_rules.paint_keyframes,
        include_animated,
        &mut ord,
        &mut out,
        0,
    );
    out
}

/// Splits a mixed `currentColor` + fixed-color SVG into exact painter's-order
/// raster leaves and isolated opacity compositing groups so native raster
/// (`image`) rendering preserves inherited `currentColor`, fixed accents,
/// `<mask>`/`<filter>` elements, and exact group-opacity compositing.
///
/// Returns `None` when the SVG is not mixed, uses unsupported `<use>`/`<image>`
/// references, or exceeds 8 raster leaves.
#[allow(dead_code)]
pub(crate) fn split_mixed_current_color_layers(markup: &str) -> Option<SplitMixedFrame> {
    let empty = std::collections::HashSet::new();
    split_mixed_current_color_layers_inner(markup, false, &empty)
}

/// Like [`split_mixed_current_color_layers`], preserving `opacity="0"` and
/// `stroke-width="0"` elements plus optional forced group ordinals so animated
/// rest poses, placeholder slots, and sampled frames share identical topology.
#[allow(dead_code)]
pub(crate) fn split_mixed_current_color_layers_with_topology(
    markup: &str,
    forced_group_ordinals: &std::collections::HashSet<usize>,
) -> Option<SplitMixedFrame> {
    split_mixed_current_color_layers_inner(markup, true, forced_group_ordinals)
}

#[allow(dead_code)]
fn split_mixed_current_color_layers_inner(
    markup: &str,
    include_zero_opacity: bool,
    forced_group_ordinals: &std::collections::HashSet<usize>,
) -> Option<SplitMixedFrame> {
    let resolved = resolve_css_var_fallbacks(markup);
    if !has_current_color(&resolved) {
        return None;
    }
    let doc = roxmltree::Document::parse(&resolved).ok()?;
    let style_texts = collect_style_texts(&doc);
    if style_texts_have_attr_selector(&style_texts, "style") {
        return None;
    }
    let css_rules = parse_paint_css(&style_texts);
    if css_rules.has_unsupported_compositing_selector {
        return None;
    }
    if style_texts
        .iter()
        .any(|st| style_text_declares_any_prop(st, &|p| p.eq_ignore_ascii_case("mix-blend-mode")))
    {
        return None;
    }
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(mbm) = n.attribute("mix-blend-mode")
            && !mbm.trim().eq_ignore_ascii_case("normal")
        {
            return None;
        }
        if let Some(style) = n.attribute("style") {
            let mut has_blend = false;
            apply_style_decls(style, |prop, val| {
                if prop.eq_ignore_ascii_case("mix-blend-mode")
                    && !val.trim().eq_ignore_ascii_case("normal")
                {
                    has_blend = true;
                }
            });
            if has_blend {
                return None;
            }
        }
    }
    let mut by_id: std::collections::HashMap<&str, roxmltree::Node<'_, '_>> =
        std::collections::HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.insert(id, n);
        }
    }
    // Splitting prunes or mutes non-inert elements per layer, so refuse when any
    // element (for example `<mask><use href="#shape"/></mask>`, `<clipPath><use .../>`,
    // `<feImage href="#shape"/>`, or `<textPath href="#track"/>`) references a non-inert
    // element outside `<defs>` / inert containers.
    let node_inside_inert = |mut n: roxmltree::Node<'_, '_>| -> bool {
        loop {
            if is_inert_container_tag(n.tag_name().name()) {
                return true;
            }
            match n.parent_element() {
                Some(p) => n = p,
                None => return false,
            }
        }
    };
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n
            .attribute("href")
            .or_else(|| n.attribute(("http://www.w3.org/1999/xlink", "href")))
            .and_then(|h| h.trim().strip_prefix('#'))
            && let Some(&target) = by_id.get(id)
            && !node_inside_inert(target)
        {
            return None;
        }
    }
    let state = PaintInherit::root_default();
    let mut dom = CollectedMixedDom {
        ops_by_node: std::collections::HashMap::new(),
        baked_leaf: std::collections::HashMap::new(),
        baked_container: std::collections::HashMap::new(),
        node_local_opacity: std::collections::HashMap::new(),
        node_ordinal: std::collections::HashMap::new(),
        node_opacity_animated: std::collections::HashSet::new(),
        node_has_opacity_inherit: std::collections::HashSet::new(),
        node_has_mask_or_filter: std::collections::HashSet::new(),
    };
    let mut next_ordinal = 0usize;
    if !collect_mixed_paint_dom(
        doc.root_element(),
        state,
        &css_rules.rules,
        &css_rules.paint_keyframes,
        &by_id,
        include_zero_opacity,
        false,
        &mut next_ordinal,
        &mut dom,
        0,
    ) {
        return None;
    }

    let mut classes = std::collections::HashMap::new();
    let (root_cc, root_fixed) = subtree_paint_classes(doc.root_element(), &dom, &mut classes, 0);
    if !root_cc || !root_fixed {
        return None;
    }

    let mut tree_items = Vec::new();
    let empty_stripped = std::collections::HashSet::new();
    if !build_mixed_layer_tree(
        doc.root_element(),
        &dom,
        &classes,
        forced_group_ordinals,
        include_zero_opacity,
        &empty_stripped,
        &mut tree_items,
    ) {
        return None;
    }
    let leaf_count = count_tree_leaves(&tree_items);
    if !(2..=8).contains(&leaf_count) {
        return None;
    }

    let strip_style_important = css_rules.has_important_paint;
    let bake_resolved_paint = css_rules.has_important_paint;
    let keep_inactive_siblings = css_rules.has_positional_selector;
    let mut baked_inert = std::collections::HashMap::new();
    if strip_style_important {
        collect_inert_important_overrides(
            doc.root_element(),
            state,
            &css_rules.rules,
            &css_rules.paint_keyframes,
            false,
            0,
            &mut baked_inert,
            0,
        );
    }
    let mut leaves = Vec::with_capacity(leaf_count);
    let mut group_opacities = Vec::new();
    let topology = emit_tree_items(
        &tree_items,
        doc.root_element(),
        resolved.len(),
        &dom,
        &baked_inert,
        strip_style_important,
        bake_resolved_paint,
        keep_inactive_siblings,
        &mut leaves,
        &mut group_opacities,
    );
    Some(SplitMixedFrame {
        topology,
        leaves,
        group_opacities,
    })
}

/// Splits every sampled frame of a mixed `currentColor` + fixed-color animated SVG
/// into a uniform painter's-order compositing tree with per-frame leaf SVGs and
/// per-frame group opacities.
#[allow(dead_code)]
pub(crate) fn split_mixed_current_color_layers_for_frames(
    raw_frames: &[String],
    base_forced_groups: &std::collections::HashSet<usize>,
) -> Option<SplitMixedAnimationFrames> {
    if raw_frames.is_empty() {
        return None;
    }
    let mut forced_groups = base_forced_groups.clone();
    for frame in raw_frames {
        forced_groups.extend(collect_translucent_group_ordinals(frame, false));
    }
    let first = split_mixed_current_color_layers_inner(&raw_frames[0], true, &forced_groups)?;
    let topology = first.topology;
    let leaf_tints: Vec<bool> = first.leaves.iter().map(|(cc, _)| *cc).collect();
    let mut per_leaf_frames: Vec<Vec<String>> = leaf_tints
        .iter()
        .map(|_| Vec::with_capacity(raw_frames.len()))
        .collect();
    let mut per_frame_group_opacities = Vec::with_capacity(raw_frames.len());
    for (i, (_, svg)) in first.leaves.into_iter().enumerate() {
        per_leaf_frames[i].push(svg);
    }
    per_frame_group_opacities.push(first.group_opacities);

    for frame in &raw_frames[1..] {
        let split = split_mixed_current_color_layers_inner(frame, true, &forced_groups)?;
        if split.topology != topology
            || split.leaves.len() != leaf_tints.len()
            || split
                .leaves
                .iter()
                .zip(&leaf_tints)
                .any(|((cc, _), expected)| cc != expected)
        {
            return None;
        }
        for (i, (_, svg)) in split.leaves.into_iter().enumerate() {
            per_leaf_frames[i].push(svg);
        }
        per_frame_group_opacities.push(split.group_opacities);
    }
    Some(SplitMixedAnimationFrames {
        topology,
        leaf_tints,
        per_leaf_frames,
        per_frame_group_opacities,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_view_box_injects_missing_viewbox_from_dimensions() {
        let without = r#"<svg xmlns="http://www.w3.org/2000/svg" width="512px" height="512px"><path d="M0 0"/></svg>"#;
        assert_eq!(
            ensure_view_box(without),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="512px" height="512px" viewBox="0 0 512 512"><path d="M0 0"/></svg>"#,
        );
        let with_vb = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M0 0"/></svg>"#;
        assert_eq!(ensure_view_box(with_vb), with_vb);
        let multibyte = "<svg a=\"图\" width=\"24\" height=\"24\"/>";
        assert_eq!(
            ensure_view_box(multibyte),
            "<svg a=\"图\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\"/>",
        );
    }

    #[test]
    fn fixed_artwork_has_no_color_input() {
        let svg = r##"<svg><path fill="#FFA000"/><path fill="#000000"/></svg>"##;
        assert!(!has_current_color(svg));
        assert_eq!(recolor(svg, Rgb::new(0, 255, 0)), svg);
    }

    #[test]
    fn mixed_artwork_keeps_its_case_insensitive_color_input() {
        let svg = r##"<svg><path fill="#FFA000"/><path stroke="CuRrEnTcOlOr"/></svg>"##;
        assert!(has_current_color(svg));
        assert_eq!(
            recolor(svg, Rgb::new(0, 255, 0)),
            r##"<svg><path fill="#FFA000"/><path stroke="#00ff00"/></svg>"##,
        );
    }

    #[test]
    fn is_white_only_svg_checks_visible_paint_css_and_default_black_fill() {
        // Real white-only loader (svg-loaders/oval style): white stroke, fill=none.
        let oval = r##"<svg width="38" height="38" viewBox="0 0 38 38" stroke="#fff"><g fill="none"><circle cx="18" cy="18" r="18"/></g></svg>"##;
        assert!(is_white_only_svg(oval));

        // White-only via <style> class rule (carbon style).
        let css_white = r##"<svg viewBox="0 0 32 32"><defs><style>.cls-1{fill:#fff;}</style></defs><path class="cls-1" d="M0 0h10v10z"/></svg>"##;
        assert!(is_white_only_svg(css_white));

        // Mask with fill="#fff" over a visible path with default black fill must NOT be white-only.
        let masked_black = r##"<svg viewBox="0 0 24 24"><defs><mask id="m"><rect width="24" height="24" fill="#fff"/></mask></defs><path d="M2 2h20v20H2z" mask="url(#m)"/></svg>"##;
        assert!(!is_white_only_svg(masked_black));

        // Default-black background path + white foreground (game-icons style) must NOT be white-only.
        let game_icon = r##"<svg viewBox="0 0 512 512"><path d="M0 0h512v512H0z"/><path fill="#fff" d="M100 100h100v100H100z"/></svg>"##;
        assert!(!is_white_only_svg(game_icon));

        // Blue inline style fills + white gradient stop (vscode-icons azurepipelines style) must NOT be white-only.
        let azure = r##"<svg viewBox="0 0 32 32"><defs><linearGradient id="b"><stop offset="0" stop-color="#fff"/></linearGradient></defs><path d="M0 0h32v32H0z" style="fill:#0f46bd"/><path d="M0 0h10v10H0z" style="fill:url(#b)"/></svg>"##;
        assert!(!is_white_only_svg(azure));
    }

    #[test]
    fn needs_raster_supersample_detects_non_canvas_svg_features() {
        assert!(needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><defs><mask id="m"><path d="M0 0"/></mask></defs></svg>"#
        ));
        assert!(needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><defs><FILTER id="f"/></defs></svg>"#
        ));
        assert!(needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><defs><pattern id="p" width="4" height="4"/></defs></svg>"#
        ));
        assert!(needs_raster_supersample(
            r#"<svg viewBox="0 0 256 256"><image href="data:image/png;base64,AA==" width="256" height="256"/></svg>"#
        ));
        assert!(needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><text x="2" y="12">Hi</text></svg>"#
        ));
        // Commented-out tags and attribute names must not trigger false positives.
        assert!(!needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><!-- <mask id="m"/> <image/> --><path id="masked" class="image" d="M0 0"/></svg>"#
        ));
        assert!(!needs_raster_supersample(
            r#"<svg viewBox="0 0 24 24"><g fill="none" stroke="currentColor"><circle cx="12" cy="12" r="9"/></g></svg>"#
        ));

        let caps = analyze_svg_capabilities(
            r#"<svg viewBox="0 0 24 24"><defs><pattern id="p"/></defs><image href="x"/></svg>"#,
        );
        assert!(caps.has_pattern && caps.has_embedded_image);
        assert!(!caps.has_mask && !caps.has_filter && !caps.has_text);
        assert!(caps.needs_raster_backend());
    }

    #[test]
    fn resolve_css_var_fallbacks_unwraps_fallback_and_preserves_bare_vars() {
        let cil = r#"<svg viewBox="0 0 512 512"><path fill="var(--ci-primary-color, currentColor)" d="M0 0"/></svg>"#;
        assert_eq!(
            resolve_css_var_fallbacks(cil),
            r#"<svg viewBox="0 0 512 512"><path fill="currentColor" d="M0 0"/></svg>"#
        );
        assert_eq!(
            recolor(cil, Rgb::new(0x0f, 0x17, 0x2a)),
            r##"<svg viewBox="0 0 512 512"><path fill="#0f172a" d="M0 0"/></svg>"##
        );

        let devicon = r##"<svg><path fill="var(--darkreader-background-00a8f4, #0086c3)"/></svg>"##;
        assert_eq!(
            resolve_css_var_fallbacks(devicon),
            r##"<svg><path fill="#0086c3"/></svg>"##
        );

        let nested = r#"<svg><path fill="var(--accent, rgb(10, 20, 30))"/></svg>"#;
        assert_eq!(
            resolve_css_var_fallbacks(nested),
            r#"<svg><path fill="rgb(10, 20, 30)"/></svg>"#
        );

        let bare = r#"<svg><path fill="var(--missing-fallback)"/></svg>"#;
        assert_eq!(resolve_css_var_fallbacks(bare), bare);
    }

    #[test]
    fn monochrome_normalization_handles_implicit_black_explicit_ink_css_and_masks() {
        let white = Rgb::new(0xf1, 0xf5, 0xf9);

        // 1. Implicit black (mdi / fa / material-symbols / bx / svg-spinners style)
        let implicit = r#"<svg viewBox="0 0 24 24"><path d="M10 20v-6h4v6"/></svg>"#;
        assert!(supports_color_adaptive(implicit));
        assert_eq!(
            normalize_monochrome(implicit).as_deref(),
            Some(r#"<svg viewBox="0 0 24 24" fill="currentColor"><path d="M10 20v-6h4v6"/></svg>"#)
        );
        assert!(recolor_adaptive(implicit, white).contains(r##"fill="#f1f5f9""##));

        // 2. Explicit dark ink (fluent / streamline / hugeicons / codex style)
        let huge = r##"<svg viewBox="0 0 24 24" fill="none"><path stroke="#141B34" stroke-width="1.5" d="M2 12h20"/></svg>"##;
        assert!(supports_color_adaptive(huge));
        assert_eq!(
            recolor_adaptive(huge, white),
            r##"<svg viewBox="0 0 24 24" fill="none"><path stroke="#f1f5f9" stroke-width="1.5" d="M2 12h20"/></svg>"##
        );

        // 3. CSS <style> monochrome (arcticons style)
        let css = r##"<svg viewBox="0 0 48 48"><defs><style>.c{fill:none;stroke:#000;}</style></defs><path class="c" d="M4 4h40"/></svg>"##;
        assert!(supports_color_adaptive(css));
        assert!(recolor_adaptive(css, white).contains("stroke:#f1f5f9"));

        // 4. Implicit black + <mask> preserves mask default black hole instead of turning it white
        let masked = r##"<svg viewBox="0 0 24 24"><defs><mask id="m"><rect fill="#fff" width="24" height="24"/><circle cx="12" cy="12" r="4"/></mask></defs><rect width="24" height="24" mask="url(#m)"/></svg>"##;
        let norm_masked = normalize_monochrome(masked).expect("masked implicit black");
        assert!(norm_masked.contains(r#"<svg viewBox="0 0 24 24" fill="currentColor">"#));
        assert!(norm_masked.contains(r##"<mask id="m" fill="#000">"##));
        assert!(norm_masked.contains(r##"<rect fill="#fff""##));

        // 5. Counterparts: game-icons (black bg + white fg), chromatic logo, and raster <image> stay untouched
        let game = r##"<svg viewBox="0 0 512 512"><path d="M0 0h512v512H0z"/><path fill="#fff" d="M100 100h100v100H100z"/></svg>"##;
        assert!(!supports_color_adaptive(game));
        assert_eq!(recolor_adaptive(game, white), game);

        let brand_red = r##"<svg viewBox="0 0 24 24"><path fill="#ff0000" d="M0 0h24v24z"/></svg>"##;
        assert!(!supports_color_adaptive(brand_red));
        assert_eq!(recolor_adaptive(brand_red, white), brand_red);

        let emoji = r#"<svg viewBox="0 0 256 256"><image href="data:image/png;base64,AA=="/></svg>"#;
        assert!(!supports_color_adaptive(emoji));
        assert_eq!(recolor_adaptive(emoji, white), emoji);

        // 6. Translucent monochrome paints (#RGBA, #RRGGBBAA, rgba) are NOT stripped to opaque
        for translucent in [
            r##"<svg viewBox="0 0 24 24"><path fill="#0008" d="M0 0h24v24z"/></svg>"##,
            r##"<svg viewBox="0 0 24 24"><path fill="#00000080" d="M0 0h24v24z"/></svg>"##,
            r#"<svg viewBox="0 0 24 24"><path fill="rgba(0, 0, 0, 0.5)" d="M0 0h24v24z"/></svg>"#,
        ] {
            assert!(!supports_color_adaptive(translucent), "must reject {translucent}");
            assert_eq!(normalize_monochrome(translucent), None);
            assert_eq!(recolor_adaptive(translucent, white), translucent);
        }

        // Opaque alpha paints and explicit fill-opacity remain normalizable
        let opaque_alpha = r##"<svg viewBox="0 0 24 24"><path fill="#000000ff" fill-opacity="0.5" d="M0 0h24v24z"/></svg>"##;
        assert!(supports_color_adaptive(opaque_alpha));
        assert_eq!(
            recolor_adaptive(opaque_alpha, white),
            r##"<svg viewBox="0 0 24 24"><path fill="#f1f5f9" fill-opacity="0.5" d="M0 0h24v24z"/></svg>"##
        );
    }

    #[test]
    fn ensure_svg_xmlns_inserts_missing_namespace_without_modifying_valid_docs() {
        let missing = r#"<svg viewBox="0 0 24 24" fill="none"><path d="M0 0h24"/></svg>"#;
        assert_eq!(
            ensure_svg_xmlns(missing).as_ref(),
            r#"<svg viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M0 0h24"/></svg>"#
        );
        let self_closing = r#"<svg viewBox="0 0 24 24"/>"#;
        assert_eq!(
            ensure_svg_xmlns(self_closing).as_ref(),
            r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"/>"#
        );
        let present = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"/>"#;
        assert!(matches!(
            ensure_svg_xmlns(present),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn opacity_animated_monochrome_svgs_normalize_and_recolor() {
        let white = Rgb::new(0xf1, 0xf5, 0xf9);

        // CSS @keyframes animating opacity on initially opacity="0" paths (svg-spinners/wifi).
        let css_wifi = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><style>.spinner_iMlZ{animation:spinner_BN13 1.451s step-end infinite}@keyframes spinner_BN13{0%,100%{opacity:0}10%,85%{opacity:1}}</style><path class="spinner_iMlZ" d="M12,21L15.6,16.2Z" opacity="0"/></svg>"#;
        let norm_css = normalize_monochrome(css_wifi).expect("css wifi normalizes");
        assert!(norm_css.contains(r#"fill="currentColor""#));
        assert!(is_pure_current_color_svg(&norm_css));
        assert!(recolor_adaptive(css_wifi, white).contains(r##"fill="#f1f5f9""##));

        // SMIL <animate attributeName="opacity"> on initially opacity="0" paths (svg-spinners/wifi-smil).
        let smil_wifi = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><path d="M12,21L15.6,16.2Z" opacity="0"><animate attributeName="opacity" dur="1.5s" values="0;1;0" repeatCount="indefinite"/></path></svg>"#;
        let norm_smil = normalize_monochrome(smil_wifi).expect("smil wifi normalizes");
        assert!(norm_smil.contains(r#"fill="currentColor""#));
        assert!(is_pure_current_color_svg(&norm_smil));
        assert!(recolor_adaptive(smil_wifi, white).contains(r##"fill="#f1f5f9""##));

        // Counterpart 1: static opacity="0" spacer with no opacity animation stays ignored.
        let static_spacer = r##"<svg viewBox="0 0 24 24"><rect opacity="0" width="24" height="24" fill="#ff0000"/><path fill="#111" d="M2 2h20v20z"/></svg>"##;
        assert!(normalize_monochrome(static_spacer).is_some());

        // Counterpart 2: chromatic opacity-animated path must NOT be misclassified as monochrome.
        let chromatic_anim = r##"<svg viewBox="0 0 24 24"><path fill="#ff0000" opacity="0" d="M2 2h20v20z"><animate attributeName="opacity" dur="1s" values="0;1;0" repeatCount="indefinite"/></path></svg>"##;
        assert_eq!(normalize_monochrome(chromatic_anim), None);
        assert_eq!(recolor_adaptive(chromatic_anim, white), chromatic_anim);
    }

    #[test]
    fn is_pure_current_color_svg_distinguishes_pure_from_mixed_artwork() {
        // Pure currentColor with <mask> containing #fff/#000 inside <defs> (line-md/peertube).
        let peertube = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><path d="M4 1l16 11-16 11Z" fill="#fff"/><path d="M12 7v10l-8-5Z" fill="#000"/></mask></defs><path d="M0 0h24v24H0z" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(is_pure_current_color_svg(peertube));

        // Pure currentColor with <clipPath> containing #fff inside <defs> (meteocons monochrome).
        let barometer = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 128 128"><circle cx="64" cy="64" r="38" stroke="currentColor" stroke-width="3"/><defs><clipPath id="c"><rect width="10" height="48" fill="#fff"/></clipPath></defs></svg>"##;
        assert!(is_pure_current_color_svg(barometer));

        // Mixed currentColor + chromatic dot (heroicons-animated/video-camera).
        let mixed_camera = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path d="M4 5h10v14H4z"/><circle cx="5" cy="7.5" fill="red" stroke="none" r="1"/></svg>"##;
        assert!(!is_pure_current_color_svg(mixed_camera));

        // Mixed currentColor + fixed twotone fill with mask (icon-park-twotone/volume-mute).
        let mixed_twotone = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 48 48"><path d="M24 6V42H6V15Z" fill="#2F88FF" stroke="currentColor" stroke-width="4"/></svg>"##;
        assert!(!is_pure_current_color_svg(mixed_twotone));

        // Fixed color (no currentColor).
        let fixed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#2563eb" d="M0 0h24v24z"/></svg>"##;
        assert!(!is_pure_current_color_svg(fixed));
    }

    #[test]
    fn ancestor_opacity_animation_does_not_revive_static_zero_opacity_child() {
        let white = Rgb::new(0xf1, 0xf5, 0xf9);
        // Ancestor <g> animates opacity, while child <rect> has static opacity="0" and chromatic fill.
        let grouped = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><animate attributeName="opacity" values="1;0.5;1" dur="1s"/><path fill="#000000" d="M2 2h10v10H2z"/><rect fill="#ff0000" opacity="0" width="24" height="24"/></g></svg>"##;
        assert!(supports_color_adaptive(grouped));
        let norm = normalize_monochrome(grouped).expect("static zero-opacity child stays ignored");
        assert!(norm.contains(r#"fill="currentColor""#));
        assert!(recolor_adaptive(grouped, white).contains(r##"fill="#f1f5f9""##));

        // Counterpart: when the chromatic child ITSELF animates opacity, it must remain multi-color.
        let child_animated = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><animate attributeName="opacity" values="1;0.5;1" dur="1s"/><path fill="#000000" d="M2 2h10v10H2z"/><rect fill="#ff0000" opacity="0" width="24" height="24"><animate attributeName="opacity" values="0;1;0" dur="1s"/></rect></g></svg>"##;
        assert!(!supports_color_adaptive(child_animated));
        assert_eq!(normalize_monochrome(child_animated), None);
    }

    #[test]
    fn split_mixed_current_color_layers_preserves_painters_order_and_masks() {
        // icon-park-twotone/volume-mute: <mask> currentColor paths + #2F88FF fill + currentColor stroke.
        let volume_mute = r##"<svg width="48" height="48" viewBox="0 0 48 48" fill="none" xmlns="http://www.w3.org/2000/svg"><rect opacity="0.01" x="30" y="18" width="13" height="13" fill="currentColor"/><mask id="m" maskUnits="userSpaceOnUse" x="30" y="18" width="13" height="13" style="mask-type: alpha"><rect x="30" y="18" width="13" height="13" fill="currentColor"/></mask><g mask="url(#m)"><path d="M40 20L32 28" stroke="currentColor" stroke-width="4"/></g><path d="M24 6V42H6V15Z" fill="#2F88FF" stroke="currentColor" stroke-width="4"/></svg>"##;
        let split = split_mixed_current_color_layers(volume_mute).expect("mixed twotone splits");
        assert_eq!(split.leaves.len(), 3);
        assert!(split.leaves[0].0); // masked cross strokes (currentColor)
        assert!(!split.leaves[1].0); // #2F88FF body fill (fixed)
        assert!(split.leaves[2].0); // body stroke (currentColor on top of fill)
        assert!(split.leaves[0].1.contains("mask=\"url(#m)\""));
        assert!(split.leaves[1].1.contains("fill=\"#2F88FF\""));
        assert!(split.leaves[1].1.contains("stroke:none;"));
        assert!(split.leaves[2].1.contains("stroke=\"currentColor\""));
        assert!(split.leaves[2].1.contains("fill:none;"));

        // meteocons/cyclone-alert-monochrome: currentColor badge BELOW fixed white "!" mark
        // inside an opacity-animated <g>, producing a uniform Group topology across all frames.
        let alert_on = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 128 128"><g opacity="1"><path fill="currentColor" d="M0 0h10v10z"/><path fill="#fff" d="M2 2h4v4z"/></g></svg>"##;
        let alert_mid = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 128 128"><g opacity="0.6068"><path fill="currentColor" d="M0 0h10v10z"/><path fill="#fff" d="M2 2h4v4z"/></g></svg>"##;
        let alert_off = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 128 128"><g opacity="0"><path fill="currentColor" d="M0 0h10v10z"/><path fill="#fff" d="M2 2h4v4z"/></g></svg>"##;
        let empty = std::collections::HashSet::new();
        let anim = split_mixed_current_color_layers_for_frames(
            &[alert_on.to_string(), alert_mid.to_string(), alert_off.to_string()],
            &empty,
        )
        .expect("animated frames split uniformly");
        assert_eq!(anim.leaf_tints, vec![true, false]);
        assert_eq!(anim.per_leaf_frames.len(), 2);
        assert_eq!(anim.per_frame_group_opacities.len(), 3);
        assert!((anim.per_frame_group_opacities[0][0] - 1.0).abs() < 1e-4);
        assert!((anim.per_frame_group_opacities[1][0] - 0.6068).abs() < 1e-4);
        assert!(anim.per_frame_group_opacities[2][0].abs() < 1e-4);
    }

    #[test]
    fn pattern_and_gradient_paint_servers_resolve_current_color() {
        // A-3: lucide-animated/construction uses <pattern id="stripes"> with stroke="currentColor".
        let construction = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><defs><pattern id="stripes" width="6" height="6" patternUnits="userSpaceOnUse"><path stroke="currentColor" d="M0 6L6 0"/></pattern></defs><rect x="2" y="6" width="20" height="8" rx="1" fill="url(#stripes)"/></svg>"#;
        assert!(is_pure_current_color_svg(construction));

        // A-5: deep DOM nesting (5+ <g> wrappers) must not trip paint-server ref depth limit.
        let deep_construction = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor"><defs><pattern id="stripes" width="6" height="6" patternUnits="userSpaceOnUse"><path stroke="currentColor" d="M0 6L6 0"/></pattern></defs><g><g><g><g><g><rect x="2" y="6" width="20" height="8" fill="url(#stripes)"/></g></g></g></g></g></svg>"#;
        assert!(is_pure_current_color_svg(deep_construction));

        // A-6: local `color="red"` on <pattern>, <g>, or <linearGradient> fixes `currentColor` locally.
        let local_color_pattern = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse" color="red"><rect width="4" height="4" fill="currentColor"/></pattern></defs><rect width="24" height="24" fill="url(#p)"/></svg>"#;
        assert!(!is_pure_current_color_svg(local_color_pattern));

        let local_color_group = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g color="red"><rect width="24" height="24" fill="currentColor"/></g></svg>"#;
        assert!(!is_pure_current_color_svg(local_color_group));

        let local_color_grad = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g" color="red"><stop offset="0" stop-color="currentColor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"#;
        assert!(!is_pure_current_color_svg(local_color_grad));

        // Mixed SVG combining a currentColor <pattern> with a fixed chromatic accent splits cleanly.
        let mixed_pattern = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><defs><pattern id="stripes" width="4" height="4" patternUnits="userSpaceOnUse"><path stroke="currentColor" d="M0 4L4 0"/></pattern></defs><rect x="2" y="2" width="12" height="12" fill="url(#stripes)"/><circle cx="18" cy="18" r="4" fill="#ff0000"/></svg>"##;
        assert!(!is_pure_current_color_svg(mixed_pattern));
        let split = split_mixed_current_color_layers(mixed_pattern).expect("pattern + fixed splits");
        assert_eq!(split.leaves.len(), 2);
        assert!(split.leaves[0].0, "currentColor pattern must land in tinted layer");
        assert!(!split.leaves[1].0, "fixed red circle must land in fixed layer");

        // Pure currentColor gradient -> pure; mixed gradient -> not pure and not mis-split.
        let pure_grad = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0" stop-color="currentColor" stop-opacity="0"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"#;
        assert!(is_pure_current_color_svg(pure_grad));

        let mixed_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="#ff0000"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/><path stroke="currentColor" d="M0 0h24"/></svg>"##;
        assert!(!is_pure_current_color_svg(mixed_grad));
        assert!(split_mixed_current_color_layers(mixed_grad).is_none());
    }

    #[test]
    fn css_specificity_important_sibling_combinators_and_paint_order_control_splitting() {
        // A-4: #badge (1,0,0) beats later rect (0,0,1).
        let specificity_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>#badge { fill: #ff0000 } rect { fill: currentColor }</style><rect x="0" y="0" width="12" height="12"/><rect id="badge" x="12" y="12" width="12" height="12"/></svg>"##;
        assert!(!is_pure_current_color_svg(specificity_svg));
        let split = split_mixed_current_color_layers(specificity_svg).expect("specificity splits");
        assert_eq!(split.leaves.len(), 2);
        assert!(split.leaves[0].0);
        assert!(!split.leaves[1].0);
        assert!(split.leaves[1].1.contains("id=\"badge\""));

        // A-4: <style> !important beats inline style="fill: currentColor".
        let important_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.fixed { fill: #ff0000 !important; }</style><rect x="0" y="0" width="12" height="12" fill="currentColor"/><rect class="fixed" x="12" y="12" width="12" height="12" style="fill: currentColor"/></svg>"##;
        assert!(!is_pure_current_color_svg(important_svg));
        let imp = split_mixed_current_color_layers(important_svg).expect("!important splits");
        assert_eq!(imp.leaves.len(), 2);
        assert!(imp.leaves[0].0);
        assert!(!imp.leaves[1].0);
        assert!(!imp.leaves[0].1.contains("class=\"fixed\""));
        assert!(imp.leaves[1].1.contains("class=\"fixed\""));

        // A-7: sibling combinators (`+` and `~`) must skip `self` and bake resolved paint.
        let adj_sib = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>circle + rect { fill: #ff0000; }</style><circle cx="4" cy="4" r="3" fill="currentColor"/><rect x="10" y="0" width="10" height="10" fill="currentColor"/></svg>"##;
        assert!(!is_pure_current_color_svg(adj_sib));
        let sib_split = split_mixed_current_color_layers(adj_sib).expect("sibling combinator splits");
        assert_eq!(sib_split.leaves.len(), 2);
        assert!(sib_split.leaves[0].0);
        assert!(!sib_split.leaves[1].0);
        assert!(sib_split.leaves[1].1.contains("#ff0000"));

        // Counterpart: `rect + rect` must NOT self-match a lone <rect>.
        let self_sib = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect + rect { fill: #ff0000; }</style><rect x="0" y="0" width="10" height="10" fill="currentColor"/></svg>"##;
        assert!(is_pure_current_color_svg(self_sib));

        // A-6: paint-order="stroke fill" emits stroke layer BEFORE fill layer.
        let stroke_first = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" fill="#ff0000" stroke="currentColor" stroke-width="4" paint-order="stroke fill"/></svg>"##;
        let po = split_mixed_current_color_layers(stroke_first).expect("paint-order splits");
        assert_eq!(po.leaves.len(), 2);
        assert!(po.leaves[0].0, "stroke (currentColor) must be painted first");
        assert!(!po.leaves[1].0, "fill (#ff0000) must be painted on top");
        assert!(po.leaves[0].1.contains("fill:none;"));
        assert!(po.leaves[1].1.contains("stroke:none;"));

        // A-10: explicit higher-priority `paint-order: inherit` overrides lower-priority `normal`.
        let inherit_po = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g paint-order="stroke"><rect x="4" y="4" width="16" height="16" fill="#ff0000" stroke="currentColor" stroke-width="4" paint-order="normal" style="paint-order:inherit"/></g></svg>"##;
        let inh_po = split_mixed_current_color_layers(inherit_po).expect("inherit paint-order splits");
        assert_eq!(inh_po.leaves.len(), 2);
        assert!(inh_po.leaves[0].0, "inherited stroke-first must win over normal attr");
        assert!(!inh_po.leaves[1].0);

        // A-3: zero-starting animated stroke-width must mark SVG as Mixed and split cleanly.
        let anim_stroke = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" fill="currentColor" stroke="#ff0000" stroke-width="0"><animate attributeName="stroke-width" values="0;4;0" dur="1s" repeatCount="indefinite"/></rect></svg>"##;
        assert!(!is_pure_current_color_svg(anim_stroke));
        let empty = std::collections::HashSet::new();
        let sw_split = split_mixed_current_color_layers_with_topology(anim_stroke, &empty)
            .expect("zero-starting animated stroke-width splits");
        assert_eq!(sw_split.leaves.len(), 2);
        assert!(sw_split.leaves[0].0);
        assert!(!sw_split.leaves[1].0);

        // Counterpart: static stroke-width="0" without animation stays ignored.
        let static_zero_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" fill="currentColor" stroke="#ff0000" stroke-width="0"/></svg>"##;
        assert!(is_pure_current_color_svg(static_zero_sw));
    }

    #[test]
    fn split_mixed_layers_and_path_length_preserve_local_xmlns() {
        // A-5 + A-9: local xmlns:xlink on <mask> survives BOTH split serialization AND pathLength dash rewriting.
        let local_ns = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><defs><rect id="r" width="24" height="24" fill="white"/></defs><mask id="m" xmlns:xlink="http://www.w3.org/1999/xlink"><use xlink:href="#r"/></mask><g mask="url(#m)"><path d="M0 12H24" pathLength="1" stroke="currentColor" stroke-dasharray="1"/></g><rect x="12" y="12" width="10" height="10" fill="#ff0000"/></svg>"##;
        let split = split_mixed_current_color_layers(local_ns).expect("local xmlns splits");
        assert_eq!(split.leaves.len(), 2);
        for (i, (_, svg)) in split.leaves.iter().enumerate() {
            assert!(
                svg.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""),
                "layer {i} lost local xmlns:xlink: {svg}"
            );
            roxmltree::Document::parse(svg)
                .unwrap_or_else(|e| panic!("layer {i} failed XML parse: {e}\n{svg}"));
            let rewritten = crate::svg_anim::resolve_path_length_dashes(svg);
            assert!(
                rewritten.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""),
                "layer {i} lost local xmlns:xlink after pathLength rewrite: {rewritten}"
            );
            roxmltree::Document::parse(&rewritten).unwrap_or_else(|e| {
                panic!("layer {i} failed XML parse after pathLength rewrite: {e}\n{rewritten}")
            });
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn split_mixed_tree_raster_matches_original_across_all_pixels_and_important_overrides() {
        fn rasterize_svg_resvg(svg_bytes: &[u8], size: u32) -> Result<Vec<u8>, String> {
            let opt = resvg::usvg::Options::default();
            let tree = resvg::usvg::Tree::from_data(svg_bytes, &opt, &resvg::usvg::Resolvers::default())
                .map_err(|e| format!("usvg parse error: {e}"))?;
            let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
                .ok_or_else(|| "invalid pixmap size".to_owned())?;
            let tree_size = tree.size();
            let scale = (size as f32 / tree_size.width()).min(size as f32 / tree_size.height());
            let tx = (size as f32 - tree_size.width() * scale) * 0.5;
            let ty = (size as f32 - tree_size.height() * scale) * 0.5;
            let ts = resvg::tiny_skia::Transform::from_translate(tx, ty).pre_scale(scale, scale);
            resvg::render(&tree, ts, &mut pixmap.as_mut());
            Ok(pixmap.take())
        }

        let (tr, tg, tb) = (0x25_u8, 0x63_u8, 0xeb_u8);
        let tint_rgb = Rgb::new(tr, tg, tb);

        // Recursively rasterizes a SplitMixedFrame using native group compositing (exact
        // match to `render_split_mixed_tree` / `double_buffered_layered_image_view`).
        fn composite_tree(
            nodes: &[LayerTopologyNode],
            leaves: &[(bool, String)],
            group_opacities: &[f32],
            tint: (u8, u8, u8),
            size: u32,
        ) -> Vec<f32> {
            let len = (size as usize) * (size as usize) * 4;
            let mut acc = vec![0.0_f32; len];
            for node in nodes {
                let child_buf = match node {
                    LayerTopologyNode::Leaf(idx) => {
                        let (is_cc, svg) = &leaves[*idx];
                        let pixels = rasterize_svg_resvg(svg.as_bytes(), size)
                            .unwrap_or_else(|e| panic!("rasterize leaf {idx} failed: {e}\n{svg}"));
                        let mut buf = vec![0.0_f32; len];
                        for px in 0..(size as usize * size as usize) {
                            let o = px * 4;
                            let a = f32::from(pixels[o + 3]) / 255.0;
                            if *is_cc {
                                buf[o] = (f32::from(tint.0) / 255.0) * a;
                                buf[o + 1] = (f32::from(tint.1) / 255.0) * a;
                                buf[o + 2] = (f32::from(tint.2) / 255.0) * a;
                                buf[o + 3] = a;
                            } else {
                                buf[o] = f32::from(pixels[o]) / 255.0;
                                buf[o + 1] = f32::from(pixels[o + 1]) / 255.0;
                                buf[o + 2] = f32::from(pixels[o + 2]) / 255.0;
                                buf[o + 3] = a;
                            }
                        }
                        buf
                    }
                    LayerTopologyNode::Group {
                        group_idx,
                        children,
                    } => {
                        let mut buf = composite_tree(children, leaves, group_opacities, tint, size);
                        let op = group_opacities[*group_idx];
                        for v in &mut buf {
                            *v *= op;
                        }
                        buf
                    }
                };
                // Premultiplied source-over: `child_buf` over `acc`.
                for px in 0..(size as usize * size as usize) {
                    let o = px * 4;
                    let src_a = child_buf[o + 3];
                    let inv = 1.0 - src_a;
                    acc[o] = child_buf[o] + acc[o] * inv;
                    acc[o + 1] = child_buf[o + 1] + acc[o + 1] * inv;
                    acc[o + 2] = child_buf[o + 2] + acc[o + 2] * inv;
                    acc[o + 3] = src_a + acc[o + 3] * inv;
                }
            }
            acc
        }

        let assert_full_image_matches = |label: &str, markup: &str| {
            let with_root_color = markup.replacen(
                "<svg ",
                &format!("<svg color=\"{}\" ", tint_rgb.hex()),
                1,
            );
            let orig_pixels = rasterize_svg_resvg(with_root_color.as_bytes(), 64)
                .unwrap_or_else(|e| panic!("{label}: orig rasterize failed: {e}"));
            let split = split_mixed_current_color_layers(markup)
                .unwrap_or_else(|| panic!("{label}: expected mixed split"));
            let comp = composite_tree(
                &split.topology,
                &split.leaves,
                &split.group_opacities,
                (tr, tg, tb),
                64,
            );
            let mut max_diff = 0_u8;
            for px in 0..(64 * 64) {
                let o = px * 4;
                for c in 0..4 {
                    let actual = (comp[o + c].clamp(0.0, 1.0) * 255.0).round() as u8;
                    let expected = orig_pixels[o + c];
                    max_diff = max_diff.max(actual.abs_diff(expected));
                }
            }
            assert!(
                max_diff <= 2,
                "{label}: max pixel diff across all 4096 pixels was {max_diff} (expected <= 2)"
            );
        };

        // A-1: Diagonal slanted "!" over triangle inside opacity="0.6068" (checks ALL anti-aliased edges!).
        let alert_aa = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none"><g id="Alert" opacity="0.6068"><path d="M2.3 29.4L16 2.7L29.7 29.4Z" fill="currentColor"/><path d="M14.3 11.2L17.7 11.2L16.8 21.6L15.2 21.6Z" fill="#fff"/><circle cx="16" cy="25.3" r="1.7" fill="#fff"/></g></svg>"##;
        assert_full_image_matches("A-1 cyclone-alert diagonal AA", alert_aa);

        // A-2a: Nested translucent groups with sibling fixed rect.
        let nested_groups = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><g opacity=".5"><g opacity=".5"><rect width="12" height="12" fill="currentColor"/><rect width="12" height="12" fill="red"/></g><rect x="20" width="10" height="10" fill="red"/></g></svg>"##;
        assert_full_image_matches("A-2a nested translucent groups", nested_groups);

        // A-2b: Single leaf with local opacity + different fill & stroke colors.
        let single_leaf_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect x="6" y="6" width="20" height="20" opacity=".5" fill="currentColor" stroke="red" stroke-width="4"/></svg>"##;
        assert_full_image_matches("A-2b single leaf opacity fill+stroke", single_leaf_op);

        // A-7: Sibling combinator `circle + rect` renders exact red rect in split raster.
        let sibling_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle + rect { fill: #ff0000; }</style><circle cx="8" cy="16" r="6" fill="currentColor"/><rect x="16" y="8" width="12" height="16" fill="currentColor"/></svg>"##;
        assert_full_image_matches("A-7 sibling combinator", sibling_svg);

        // A-8a: Same-leaf inline `fill:red !important; stroke:currentColor` under locked usvg 0.48.1.
        let inline_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect x="6" y="6" width="20" height="20" style="fill:#ff0000 !important;stroke:currentColor;stroke-width:4"/></svg>"##;
        assert_full_image_matches("A-8a inline !important fill + cc stroke", inline_imp);

        // A-8b: Stylesheet `rect { fill: #ff0000 !important; stroke: currentColor }` under locked usvg 0.48.1.
        let css_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>rect { fill: #ff0000 !important; stroke: currentColor; stroke-width: 4; }</style><rect x="6" y="6" width="20" height="20"/></svg>"##;
        assert_full_image_matches("A-8b stylesheet !important fill + cc stroke", css_imp);

        // F-01: UTF-8 string with `!` and multi-byte chars inside <style> must not panic and must preserve string.
        let utf8_css = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>.ink { fill: currentColor !important; } .label { font-family: "!Noto中文"; }</style><rect class="ink" x="2" y="2" width="12" height="28" style="fill:#00ff00"/><rect x="18" y="2" width="12" height="28" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("F-01 UTF-8 bang in style string", utf8_css);
        assert_eq!(
            strip_important_from_style_text(r#".a{font-family:"!Noto中文";fill:red !important;stop-color:blue !important}/* !important */.b{fill:!Noto中文}"#),
            r#".a{font-family:"!Noto中文";fill:red ;stop-color:blue !important}/* !important */.b{fill:!Noto中文}"#
        );

        // F-07a: Sibling combinator restoring visibility on a hidden fixed-color rect.
        let sib_vis = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle + rect { visibility: visible; fill: #ff0000; }</style><circle cx="8" cy="16" r="6" fill="currentColor"/><rect x="16" y="8" width="12" height="16" visibility="hidden"/></svg>"##;
        assert_full_image_matches("F-07a sibling combinator visibility", sib_vis);

        // F-07b: Sibling combinator setting opacity on a fixed-color container <g>.
        let sib_group_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle + g { opacity: 0.5; }</style><circle cx="8" cy="16" r="6" fill="currentColor"/><g><rect x="16" y="8" width="12" height="16" fill="#ff0000"/></g></svg>"##;
        assert_full_image_matches("F-07b sibling combinator group opacity", sib_group_op);

        // F-07c: Sibling combinator overriding display="none" on a fixed-color rect.
        let sib_disp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle + rect { display: inline; fill: #ff0000; }</style><circle cx="8" cy="16" r="6" fill="currentColor"/><rect x="16" y="8" width="12" height="16" display="none"/></svg>"##;
        assert_full_image_matches("F-07c sibling combinator display", sib_disp);

        // F-08a: `!important` on `stop-color` in <defs> gradient must stay intact when `.ink` strips `!important`.
        let grad_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>.ink { fill: currentColor !important; } stop { stop-color: #ff0000 !important; }</style><defs><linearGradient id="g"><stop offset="0" style="stop-color:#0000ff"/><stop offset="1" style="stop-color:#0000ff"/></linearGradient></defs><rect class="ink" x="2" y="2" width="12" height="28" fill="#00ff00"/><rect x="18" y="2" width="12" height="28" fill="url(#g)"/></svg>"##;
        assert_full_image_matches("F-08a stop-color !important preserved", grad_imp);

        // F-08b: `!important` on `fill` matching an inert `<mask><rect>` must be baked on the mask rect.
        let mask_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>rect { fill: #ffffff !important; } .ink { fill: currentColor !important; } .fix { fill: #ff0000 !important; }</style><defs><mask id="m"><rect width="32" height="32" style="fill:#000000"/></mask></defs><g mask="url(#m)"><path class="ink" d="M2 2h12v28H2z" style="fill:#00ff00"/></g><circle class="fix" cx="24" cy="16" r="6" style="fill:#0000ff"/></svg>"##;
        assert_full_image_matches("F-08b inert mask !important baked", mask_imp);

        // F-09: `opacity: inherit` overrides lower-priority `opacity="0"` even when parent <g> is lifted into a Group.
        let op_inherit = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><g opacity=".5"><rect width="14" height="32" fill="currentColor"/><rect x="18" width="14" height="32" fill="#ff0000" opacity="0" style="opacity:inherit"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(op_inherit));
        assert_full_image_matches("F-09 opacity:inherit inside lifted group", op_inherit);

        // F-02: single-color semi-transparent masked branch still splits and matches raster.
        let single_color_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><defs><mask id="m"><rect width="32" height="32" fill="white" opacity=".5"/></mask></defs><g opacity=".5" mask="url(#m)"><rect width="16" height="32" fill="currentColor"/></g><rect x="16" width="16" height="32" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("F-02 single-color masked branch", single_color_mask);

        // R13 A-01: Percentage opacity (`50%`) creates an isolated Group and matches original raster.
        let pct_group = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><g opacity="50%"><rect width="32" height="32" fill="currentColor"/><rect width="32" height="32" fill="#ff0000"/></g></svg>"##;
        assert_full_image_matches("R13 A-01 percentage group opacity", pct_group);

        // R13 A-03: Sibling combinator `circle + rect { mask: url(#m); }` preserves mask via DOM stub.
        let sib_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle + rect { mask: url(#m); }</style><defs><mask id="m"><rect width="32" height="32" fill="white" opacity=".5"/></mask></defs><circle cx="8" cy="16" r="6" fill="currentColor"/><rect x="16" y="8" width="12" height="16" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("R13 A-03 sibling combinator mask", sib_mask);

        // R13 A-04: Direct child `<mask>` under `<svg>` keeps `!important` white fill over inline black.
        let direct_mask_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>mask { fill: white !important; }</style><mask id="m" style="fill:black"><rect width="32" height="32"/></mask><rect width="16" height="32" fill="currentColor" mask="url(#m)"/><rect x="16" width="16" height="32" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("R13 A-04 direct mask !important", direct_mask_imp);

        // R14 F-02: `circle[fill] + rect { mask: url(#m); }` preserves XML `fill` on hidden stub.
        let sib_attr_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>circle[fill] + rect { mask: url(#m); }</style><defs><mask id="m"><rect width="32" height="32" fill="white" opacity=".5"/></mask></defs><circle cx="8" cy="16" r="6" fill="currentColor"/><rect x="16" y="8" width="12" height="16" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("R14 F-02 sibling attr selector mask", sib_attr_mask);

        // R14 F-03: Direct `<linearGradient>` under `<svg>` preserves `color: red !important` over inline blue.
        let direct_grad_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>linearGradient { color: #ff0000 !important; }</style><linearGradient id="g" style="color:#0000ff"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient><rect width="16" height="32" fill="currentColor"/><rect x="16" width="16" height="32" fill="url(#g)"/></svg>"##;
        assert_full_image_matches("R14 F-03 direct linearGradient color !important", direct_grad_imp);

        // R14 F-05 counterpart: `userSpaceOnUse` clipPath on mixed group still splits and matches raster.
        let user_space_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><defs><clipPath id="c" clipPathUnits="userSpaceOnUse"><rect x="0" y="0" width="24" height="32"/></clipPath></defs><g clip-path="url(#c)"><rect x="0" y="0" width="16" height="32" fill="currentColor"/><rect x="16" y="0" width="16" height="32" fill="#ff0000"/></g></svg>"##;
        assert_full_image_matches("R14 F-05 userSpaceOnUse clipPath", user_space_clip);

        // R15 A-02: Active leaf must NOT add `stroke="none"` XML attr that triggers `rect[stroke] { opacity: 0; }`.
        let attr_sel_active = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><style>rect[stroke] { opacity: 0; }</style><defs><mask id="m"><rect width="32" height="32" fill="white"/></mask></defs><rect x="0" y="0" width="16" height="32" fill="currentColor" mask="url(#m)"/><rect x="16" y="0" width="16" height="32" fill="#ff0000"/></svg>"##;
        assert_full_image_matches("R15 A-02 active leaf preserves XML attrs for rect[stroke]", attr_sel_active);
    }

    #[test]
    fn round12_mask_filter_and_inherited_stroke_width_guards() {
        // F-02: Mixed-color group with semi-transparent mask must refuse splitting (both translucent & opaque).
        let mixed_masked_translucent = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g opacity=".5" mask="url(#m)"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(mixed_masked_translucent).is_none());

        let mixed_masked_opaque = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g mask="url(#m)"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(mixed_masked_opaque).is_none());

        // R13 A-02: `:first-child` CSS mask/filter selector on mixed group must refuse splitting.
        let first_child_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>g.fx:first-child { mask: url(#m); }</style><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g><g class="fx"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></g></svg>"##;
        assert!(split_mixed_current_color_layers(first_child_mask).is_none());

        // R13 A-02 counterpart: non-first-child `<g class="fx">` is NOT matched by `:first-child`, so it splits.
        let second_child_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>g.fx:first-child { mask: url(#m); }</style><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g><g/><g class="fx"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></g></svg>"##;
        assert!(split_mixed_current_color_layers(second_child_mask).is_some());

        // F-03: CSS-applied ancestor filter and self-applied filter on mixed group must refuse splitting.
        let css_ancestor_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.fx { filter: url(#blur); }</style><defs><filter id="blur"><feGaussianBlur stdDeviation="2"/></filter></defs><g class="fx"><g opacity=".5"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></g></svg>"##;
        assert!(split_mixed_current_color_layers(css_ancestor_filter).is_none());

        let self_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="blur"><feGaussianBlur stdDeviation="2"/></filter></defs><g filter="url(#blur)" opacity=".5"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(self_filter).is_none());

        // F-04: Ancestor `<animate attributeName="stroke-width">` propagates to child inheriting stroke-width.
        let ancestor_anim_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="6" cy="6" r="4" fill="currentColor"/><g stroke="red" stroke-width="0" fill="none"><animate attributeName="stroke-width" values="0;4;0" dur="1s" repeatCount="indefinite"/><path d="M2 16H22"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(ancestor_anim_sw));

        // F-04 counterpart: Explicit static `stroke-width="0"` on child terminates ancestor stroke-width animation.
        let child_override_zero_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="6" cy="6" r="4" fill="currentColor"/><g stroke="red" stroke-width="0" fill="none"><animate attributeName="stroke-width" values="0;4;0" dur="1s" repeatCount="indefinite"/><path stroke-width="0" d="M2 16H22"/></g></svg>"##;
        assert!(is_pure_current_color_svg(child_override_zero_sw));

        // R13 A-05: Animated parent `<g opacity="0">` propagates dynamic opacity to `opacity="inherit"` child.
        let anim_parent_op_inherit = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="6" cy="6" r="4" fill="currentColor"/><g opacity="0"><animate attributeName="opacity" values="0;1;0" dur="1s" repeatCount="indefinite"/><rect x="12" width="12" height="24" fill="red" opacity="inherit"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(anim_parent_op_inherit));

        // R13 A-05 counterpart: Fixed `opacity="0"` child inside animated parent stays ignored.
        let anim_parent_op_fixed_zero = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="6" cy="6" r="4" fill="currentColor"/><g opacity="0"><animate attributeName="opacity" values="0;1;0" dur="1s" repeatCount="indefinite"/><rect x="12" width="12" height="24" fill="red" opacity="0"/></g></svg>"##;
        assert!(is_pure_current_color_svg(anim_parent_op_fixed_zero));

        // R14 F-01: CSS comments inside declarations/selectors must not bypass mask/filter split guards.
        let commented_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>/* c */ .fx { /* alpha mask */ mask: url(#m); }</style><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g class="fx"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(commented_mask).is_none());

        // R14 F-04: Non-zero low initial opacity (`0.1 * 0.1 = 0.01 <= 0.02`) on animated parent
        // + `opacity="inherit"` child must NOT be skipped as pure currentColor.
        let low_nonzero_anim = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="6" cy="6" r="4" fill="currentColor"/><g opacity="0.1"><animate attributeName="opacity" values="0.1;1;0.1" dur="1s" repeatCount="indefinite"/><rect width="12" height="12" fill="red" opacity="inherit"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(low_nonzero_anim));

        // R14 F-05: Mixed group with `clipPathUnits="objectBoundingBox"` must refuse splitting.
        let obb_clip_mixed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="0.5" height="1"/></clipPath></defs><g clip-path="url(#c)"><rect x="0" y="0" width="12" height="24" fill="currentColor"/><rect x="12" y="0" width="12" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(obb_clip_mixed).is_none());

        // R14 F-06: `<feFlood flood-color="red"/>` introduces fixed color -> must NOT be PureTint.
        let flood_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feFlood flood-color="red"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(flood_filter));

        // R14 F-06 counterpart: pure `<feGaussianBlur>` preserves monochrome PureTint.
        let blur_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="b"><feGaussianBlur stdDeviation="2"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#b)"/></svg>"##;
        assert!(is_pure_current_color_svg(blur_filter));

        // R15 A-01: CSS comment inside compound selector (`g/**/.fx`) must NOT become a descendant combinator.
        let compound_comment_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>g/**/.fx { mask: url(#m); }</style><defs><mask id="m"><rect width="24" height="24" fill="white" opacity=".5"/></mask></defs><g class="fx"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(compound_comment_mask).is_none());

        // R15 A-02: `[style]` attribute selector refuses splitting because overrides mutate `style`.
        let style_attr_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[style] { opacity: 0; }</style><rect width="12" height="24" fill="currentColor"/><rect x="12" width="12" height="24" fill="red"/></svg>"##;
        assert!(split_mixed_current_color_layers(style_attr_sel).is_none());

        // R15 A-03: CSS-referenced nested `objectBoundingBox` clipPath refuses splitting.
        let nested_css_obb_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><clipPath id="inner" clipPathUnits="objectBoundingBox"><rect width="0.5" height="1"/></clipPath><clipPath id="outer" style="clip-path:url(#inner)"><rect width="24" height="24"/></clipPath></defs><g clip-path="url(#outer)"><rect x="0" y="0" width="12" height="24" fill="currentColor"/><rect x="12" y="0" width="12" height="24" fill="red"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(nested_css_obb_clip).is_none());

        // R15 A-04: `feComposite operator="arithmetic" k4="1"` and `in="SourceAlpha"` synthesize non-source RGB.
        let arith_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feComposite in="SourceGraphic" in2="SourceGraphic" operator="arithmetic" k4="1"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(arith_filter));

        let src_alpha_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feGaussianBlur in="SourceAlpha" stdDeviation="2"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(src_alpha_filter));

        // R15 A-05: Matita's real 383-icon pencil-tooth filter (`feTurbulence -> feColorMatrix -> feComposite in="SourceGraphic" in2="tooth" operator="in"`)
        // preserves SourceGraphic RGB and must allow PureTint + monochrome normalization.
        let matita_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="pencil"><feTurbulence type="fractalNoise" baseFrequency="0.65" numOctaves="3" result="noise"/><feColorMatrix in="noise" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0" result="tooth"/><feComposite in="SourceGraphic" in2="tooth" operator="in"/></filter></defs><path d="M2 12h20" stroke="currentColor" stroke-width="2" fill="none" filter="url(#pencil)"/></svg>"##;
        assert!(is_pure_current_color_svg(matita_cc));

        let matita_black = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="pencil"><feTurbulence type="fractalNoise" baseFrequency="0.65" numOctaves="3" result="noise"/><feColorMatrix in="noise" type="matrix" values="0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0" result="tooth"/><feComposite in="SourceGraphic" in2="tooth" operator="in"/></filter></defs><path d="M2 12h20" stroke="#000000" stroke-width="2" fill="none" filter="url(#pencil)"/></svg>"##;
        assert!(normalize_monochrome(matita_black).is_some());

        // R15 A-06: Animated fixed `fill` (`currentColor;red;currentColor`) is NOT PureTint;
        // animating only `currentColor;none;currentColor` remains PureTint.
        let anim_fixed_fill = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="currentColor"><animate attributeName="fill" values="currentColor;red;currentColor" calcMode="discrete" dur="1s"/></rect></svg>"##;
        assert!(!is_pure_current_color_svg(anim_fixed_fill));

        let anim_cc_none_fill = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="currentColor"><animate attributeName="fill" values="currentColor;none;currentColor" calcMode="discrete" dur="1s"/></rect></svg>"##;
        assert!(is_pure_current_color_svg(anim_cc_none_fill));

        // R16 B-01: Multibyte UTF-8 attribute selector `rect[数据]` must NOT panic in `[style]` check.
        let unicode_attr_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[数据] { fill: red; }</style><rect width="24" height="24" fill="#000"/></svg>"##;
        assert!(normalize_monochrome(unicode_attr_sel).is_some());

        // R16 B-02: `luminanceToAlpha` on `SourceGraphic` makes alpha depend on RGB -> reject PureTint.
        let lum_alpha_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feColorMatrix in="SourceGraphic" type="luminanceToAlpha" result="lum"/><feComposite in="SourceGraphic" in2="lum" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(lum_alpha_filter));

        // R16 B-03: Alpha-only `feComponentTransfer` preserves SourceGraphic RGB -> allow PureTint + monochrome.
        let alpha_transfer_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feComponentTransfer><feFuncA type="linear" slope="0.5"/></feComponentTransfer></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(is_pure_current_color_svg(alpha_transfer_cc));
        let alpha_transfer_black = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feComponentTransfer><feFuncA type="linear" slope="0.5"/></feComponentTransfer></filter></defs><rect width="24" height="24" fill="#000" filter="url(#f)"/></svg>"##;
        assert!(normalize_monochrome(alpha_transfer_black).is_some());

        // R16 B-03 counterpart: `feComponentTransfer` mutating RGB (`feFuncR`) must reject PureTint.
        let rgb_transfer = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feComponentTransfer><feFuncR type="linear" slope="0.5"/></feComponentTransfer></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(rgb_transfer));

        // R16 B-04: `<marker>` with fixed red arrow referenced via `marker-end` rejects PureTint;
        // pure `currentColor` `<marker>` remains PureTint.
        let red_marker = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><marker id="arrow" viewBox="0 0 10 10" markerWidth="6" markerHeight="6"><path d="M0 0L10 5L0 10Z" fill="red"/></marker></defs><path d="M2 12H20" fill="none" stroke="currentColor" marker-end="url(#arrow)"/></svg>"##;
        assert!(!is_pure_current_color_svg(red_marker));

        let cc_marker = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><marker id="arrow" viewBox="0 0 10 10" markerWidth="6" markerHeight="6"><path d="M0 0L10 5L0 10Z" fill="currentColor"/></marker></defs><path d="M2 12H20" fill="none" stroke="currentColor" marker-end="url(#arrow)"/></svg>"##;
        assert!(is_pure_current_color_svg(cc_marker));

        // R16 B-06: Non-zero low-opacity (`opacity="0.02"`) fixed red shapes must NOT be skipped by PureTint.
        let low_op_red = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="currentColor"/><rect width="24" height="24" fill="red" opacity="0.02"/></svg>"##;
        assert!(!is_pure_current_color_svg(low_op_red));
        assert!(!is_pure_or_empty_current_color_svg(low_op_red));

        // R17 C-01: Multi-stage filter carrying SourceGraphic RGB taint via luminanceToAlpha -> feComposite -> luminanceToAlpha.
        let indirect_lum = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feColorMatrix in="SourceGraphic" type="luminanceToAlpha" result="lum1"/><feFlood flood-color="white" result="w"/><feComposite in="w" in2="lum1" operator="in" result="cut"/><feFlood flood-color="black" result="bg"/><feComposite in="cut" in2="bg" operator="over" result="comp"/><feColorMatrix in="comp" type="luminanceToAlpha" result="lum2"/><feComposite in="SourceGraphic" in2="lum2" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(indirect_lum));

        // R17 C-02: Alpha transforms that map A=0 -> A>0 (`feFuncA intercept="1"` or matrix a19!=0) reject PureTint.
        let alpha_fill_bg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feComponentTransfer><feFuncA type="linear" slope="0" intercept="1"/></feComponentTransfer></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(alpha_fill_bg));
        let matrix_alpha_bias = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feColorMatrix type="matrix" values="1 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 1 0.5"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(matrix_alpha_bias));

        // R17 C-03: `<use>` referencing `<symbol fill="red">` honors symbol's own fill declaration.
        let sym_red = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><symbol id="s" fill="red" viewBox="0 0 10 10"><rect width="10" height="10"/></symbol></defs><use href="#s" fill="currentColor" width="10" height="10"/></svg>"##;
        assert!(!is_pure_current_color_svg(sym_red));

        // R17 C-04: `<text>` with nested fixed-red `<tspan>` rejects PureTint AND refuses mixed splitting.
        let text_tspan = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><text x="0" y="16" fill="currentColor">A<tspan fill="red">B</tspan></text></svg>"##;
        assert!(!is_pure_current_color_svg(text_tspan));
        assert!(split_mixed_current_color_layers(text_tspan).is_none());

        // R17 C-05: Deep nesting (>32 groups) does NOT silently ignore fixed red or drop it during splitting.
        let deep_open = "<g>".repeat(35);
        let deep_close = "</g>".repeat(35);
        let deep_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="24" fill="currentColor"/>{deep_open}<rect x="12" width="12" height="24" fill="red"/>{deep_close}</svg>"##
        );
        assert!(!is_pure_current_color_svg(&deep_svg));
        let deep_split = split_mixed_current_color_layers(&deep_svg).expect("35-deep splits cleanly");
        assert_eq!(deep_split.leaves.len(), 2);

        // Over max depth (135 > 128) conservatively rejects both PureTint and splitting.
        let extreme_open = "<g>".repeat(135);
        let extreme_close = "</g>".repeat(135);
        let extreme_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="24" fill="currentColor"/>{extreme_open}<rect x="12" width="12" height="24" fill="red"/>{extreme_close}</svg>"##
        );
        assert!(!is_pure_current_color_svg(&extreme_svg));
        assert!(split_mixed_current_color_layers(&extreme_svg).is_none());

        // R18 D-01: `<textPath fill="red">ABC</textPath>` directly inside `<text>` rejects PureTint.
        let text_path_red = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40"><defs><path id="p" d="M0 30H100"/></defs><rect width="10" height="10" fill="currentColor"/><text><textPath href="#p" fill="red">ABC</textPath></text></svg>"##;
        assert!(!is_pure_current_color_svg(text_path_red));

        // R18 D-03: Local fragment `feImage href="#ink"` referencing `currentColor` rejects PureTint.
        let fe_image_local = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><rect id="ink" width="24" height="24" fill="currentColor"/><filter id="f"><feImage href="#ink" result="img"/><feColorMatrix in="img" type="luminanceToAlpha" result="lum"/><feComposite in="SourceGraphic" in2="lum" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(fe_image_local));

        // R18 D-04: Luminance `<mask>` containing `currentColor` rejects PureTint (Radix panel-*),
        // while `mask-type: alpha` with `currentColor` still allows PureTint.
        let lum_cc_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><rect width="24" height="24" fill="currentColor"/></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(!is_pure_current_color_svg(lum_cc_mask));

        let alpha_cc_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m" style="mask-type: alpha"><rect width="24" height="24" fill="currentColor"/></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(is_pure_current_color_svg(alpha_cc_mask));

        // R18 D-05: Percentage `stroke-width="10%"` inside `<g stroke-width="0">` is visible,
        // rejects PureTint on red stroke, and preserves `10%` during mixed splitting.
        let pct_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="currentColor"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" stroke-width="10%"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(pct_sw));
        let pct_sw_split = split_mixed_current_color_layers(pct_sw).expect("10% stroke splits");
        assert_eq!(pct_sw_split.leaves.len(), 2);

        // R19 E-01: `<mask><use href="#shape"/></mask>` referencing a visible shape outside `<defs>`
        // must refuse splitting so layer pruning never breaks the mask reference.
        let mask_uses_visible = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><use href="#shape"/></mask></defs><rect id="shape" width="12" height="12" fill="white"/><rect x="12" width="12" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(split_mixed_current_color_layers(mask_uses_visible).is_none());

        // R19 E-02: Alpha mask with chained luminance `mask="url(#lum)"` (on `<mask>` itself OR on a child)
        // must still detect `currentColor` dependency and reject PureTint.
        let alpha_chained_lum = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="lum"><rect width="24" height="24" fill="currentColor"/></mask><mask id="m" style="mask-type:alpha" mask="url(#lum)"><rect width="24" height="24" fill="white"/></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(!is_pure_current_color_svg(alpha_chained_lum));

        let alpha_child_lum = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="lum"><rect width="24" height="24" fill="currentColor"/></mask><mask id="m" style="mask-type:alpha"><rect width="24" height="24" fill="white" mask="url(#lum)"/></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(!is_pure_current_color_svg(alpha_child_lum));

        // R19 E-03: Luminance mask whose child applies a nested luminance mask using `currentColor`
        // must propagate `has_cc = true` and reject PureTint.
        let nested_lum_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="inner"><rect width="24" height="24" fill="currentColor"/></mask><mask id="outer"><rect width="24" height="24" fill="white" mask="url(#inner)"/></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#outer)"/></svg>"##;
        assert!(!is_pure_current_color_svg(nested_lum_mask));

        // R19 E-04: `<feFlood>` styled with `flood-color: currentColor` via `<style>` or `flood-color: inherit`
        // via inline style must reject PureTint.
        let fe_flood_css = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>feFlood { flood-color: currentColor }</style><defs><filter id="f"><feFlood result="fl"/><feColorMatrix in="fl" type="luminanceToAlpha" result="lum"/><feComposite in="SourceGraphic" in2="lum" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(fe_flood_css));

        let fe_flood_inherit = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feFlood style="flood-color:inherit" result="fl"/><feColorMatrix in="fl" type="luminanceToAlpha" result="lum"/><feComposite in="SourceGraphic" in2="lum" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(fe_flood_inherit));

        // R19 E-05: Additional CSS length units (`4Q`) and math functions (`calc(...)`) on `stroke-width`
        // override ancestor `stroke-width="0"`.
        let q_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="currentColor"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" stroke-width="4Q"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(q_sw));
        let calc_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="currentColor"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:calc(1px + 1px)"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(calc_sw));

        // R19 E-06: XML comment inside `<style>` must not hide rules after the comment from paint CSS parsing.
        let comment_split_style = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.a{fill:currentColor}<!--split-->.b{fill:red}</style><rect class="a" width="12" height="24"/><rect class="b" x="12" width="12" height="24"/></svg>"##;
        assert!(!is_pure_current_color_svg(comment_split_style));

        // R20 F-01: `<pattern>` containing a luminance `<mask>` using `currentColor` must NOT classify as PureTint.
        let pat_lum_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><rect width="24" height="24" fill="currentColor"/></mask><pattern id="p" patternUnits="userSpaceOnUse" width="24" height="24"><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></pattern></defs><rect width="24" height="24" fill="url(#p)"/></svg>"##;
        assert!(!is_pure_current_color_svg(pat_lum_mask));

        // R20 F-02: Hidden `<image display="none"/>` before `<rect fill="currentColor"/>` inside a luminance mask
        // must NOT short-circuit before inspecting the `currentColor` sibling.
        let mask_hidden_image_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><mask id="m"><g><image display="none" width="1" height="1"/><rect width="24" height="24" fill="currentColor"/></g></mask></defs><rect width="24" height="24" fill="currentColor" mask="url(#m)"/></svg>"##;
        assert!(!is_pure_current_color_svg(mask_hidden_image_cc));

        // R20 F-03: Invalid CSS `flood-color:bogus` declaration must NOT override valid `flood-color:currentColor`.
        let flood_bogus = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feFlood style="flood-color:currentColor;flood-color:bogus" result="color"/><feColorMatrix in="color" type="luminanceToAlpha" result="alpha"/><feComposite in="SourceGraphic" in2="alpha" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(flood_bogus));

        // R20 F-04: `stroke-width:initial` resets to `1` and overrides ancestor `stroke-width="0"`.
        let sw_initial = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="currentColor"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:initial"/></g></svg>"##;
        assert!(!is_pure_current_color_svg(sw_initial));
        let sw_initial_white = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="white"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:initial"/></g></svg>"##;
        assert!(!is_white_only_svg(sw_initial_white));

        // R20 F-05: Invalid unit `stroke-width:0invalid` must be ignored so earlier `2px` stays active.
        let sw_invalid_unit = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="white"/><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:2px;stroke-width:0invalid"/></svg>"##;
        assert!(!is_white_only_svg(sw_invalid_unit));

        // R20 F-06: Monochrome `<style>` declaration split by XML comment (`fi<!--split-->ll:#000`) recolors cleanly.
        let split_css_mono = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.ink{fi<!--split-->ll:#000}</style><rect class="ink" width="24" height="24"/></svg>"##;
        assert!(supports_color_adaptive(split_css_mono));
        let recolored_split_css = recolor_adaptive(split_css_mono, Rgb::new(255, 0, 0));
        assert!(
            recolored_split_css.contains("fill:#ff0000"),
            "comment-split monochrome CSS must recolor: {recolored_split_css}"
        );

        // R20 F-07: Shared `<style>` rule used by both visible artwork and a luminance `<mask>` hole
        // must NOT normalize and destroy the mask hole.
        let shared_mask_css = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.ink{fill:#000}</style><defs><mask id="m"><rect width="24" height="24" fill="#fff"/><circle class="ink" cx="12" cy="12" r="5"/></mask></defs><rect class="ink" width="24" height="24" mask="url(#m)"/></svg>"##;
        assert!(!supports_color_adaptive(shared_mask_css));
        assert_eq!(recolor_adaptive(shared_mask_css, Rgb::new(255, 255, 255)), shared_mask_css);

        // R20 F-08: Default-black gradient `<stop offset="0"/>` (no explicit `stop-color`) recolors cleanly.
        let implicit_black_stops = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        assert!(supports_color_adaptive(implicit_black_stops));
        let recolored_stops = recolor_adaptive(implicit_black_stops, Rgb::new(255, 0, 0));
        assert!(
            recolored_stops.contains(r##"stop-color="#ff0000""##),
            "default-black gradient stops must recolor: {recolored_stops}"
        );

        // R21-01: Luminance `<mask>` referencing an external `<pattern>` with `#000` must NOT normalize.
        let mask_ext_pattern = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><pattern id="p" patternUnits="userSpaceOnUse" width="24" height="24"><rect width="24" height="24" fill="#fff"/><circle cx="12" cy="12" r="5" fill="#000"/></pattern><mask id="m"><rect width="24" height="24" fill="url(#p)"/></mask></defs><rect width="24" height="24" fill="#000" mask="url(#m)"/></svg>"##;
        assert!(!supports_color_adaptive(mask_ext_pattern));
        assert_eq!(recolor_adaptive(mask_ext_pattern, Rgb::new(255, 255, 255)), mask_ext_pattern);

        // R21-02: Invalid `flood-color:bogus` in the SAME CSS rule must NOT overwrite valid `currentColor`.
        let flood_css_bogus = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.f{flood-color:currentColor;flood-color:bogus}</style><defs><filter id="f"><feFlood class="f" result="color"/><feColorMatrix in="color" type="luminanceToAlpha" result="alpha"/><feComposite in="SourceGraphic" in2="alpha" operator="in"/></filter></defs><rect width="24" height="24" fill="currentColor" filter="url(#f)"/></svg>"##;
        assert!(!is_pure_current_color_svg(flood_css_bogus));

        // R21-03: `<image visibility="hidden"/>` does not render and must NOT block white-only or monochrome detection.
        let hidden_vis_image = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><image visibility="hidden" width="24" height="24" href="image.png"/><rect width="24" height="24" fill="white"/></svg>"##;
        assert!(is_white_only_svg(hidden_vis_image));

        // R21-04: `stroke-width:revert` inherits ancestor `0` (does NOT reset to `1`).
        let sw_revert = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="white"/><g stroke-width="0"><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:revert"/></g></svg>"##;
        assert!(is_white_only_svg(sw_revert));

        // R21-05: Zero-valued `calc(1px - 1px)` evaluates to 0 width (invisible stroke).
        let sw_calc_zero = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" fill="white"/><path d="M2 16H22" fill="none" stroke="red" style="stroke-width:calc(1px - 1px)"/></svg>"##;
        assert!(is_white_only_svg(sw_calc_zero));

        // R21-06: CSS comment before color value (`.ink{fill:/* ink */#000}`) must recolor cleanly.
        let css_comment_mono = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.ink{fill:/* ink */#000}</style><rect class="ink" width="24" height="24"/></svg>"##;
        assert!(supports_color_adaptive(css_comment_mono));
        assert!(recolor_adaptive(css_comment_mono, Rgb::new(255, 0, 0)).contains("fill:#ff0000"));

        // R21-07: Near-black explicit stop `#080808` paired with implicit black `<stop offset="1"/>`
        // recolors BOTH stops regardless of order.
        let near_black_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0" stop-color="#080808"/><stop offset="1"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        assert!(supports_color_adaptive(near_black_grad));
        let recolored_near_black = recolor_adaptive(near_black_grad, Rgb::new(255, 0, 0));
        assert_eq!(
            recolored_near_black.matches(r##"stop-color="#ff0000""##).count(),
            2,
            "both explicit near-black and implicit black stops must recolor: {recolored_near_black}"
        );

        // R21-08: `<title>currentColor example</title>` must NOT falsely match `has_current_color`
        // or get overwritten during `recolor_adaptive`.
        let title_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><title>currentColor example</title><rect width="24" height="24" fill="#000"/></svg>"##;
        assert!(!has_current_color(title_cc));
        assert!(supports_color_adaptive(title_cc));
        let recolored_title = recolor_adaptive(title_cc, Rgb::new(255, 0, 0));
        assert!(recolored_title.contains("<title>currentColor example</title>"), "{recolored_title}");
        assert!(recolored_title.contains(r##"fill="#ff0000""##), "{recolored_title}");

        // R22-01: `<defs fill="white"><mask id="m"><rect/></mask></defs>` with implicit-black outer rect
        // must NOT inject `fill="#000"` on `<mask>` and turn the white mask black.
        let defs_white_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs fill="white"><mask id="m"><rect width="24" height="24"/></mask></defs><rect width="24" height="24" mask="url(#m)"/></svg>"##;
        let recolored_defs_mask = recolor_adaptive(defs_white_mask, Rgb::new(255, 0, 0));
        assert!(
            recolored_defs_mask.contains(r#"<mask id="m">"#),
            "mask inheriting white from <defs fill=white> must not get fill=#000 injected: {recolored_defs_mask}"
        );
        assert!(
            recolored_defs_mask.contains(r##"fill="#ff0000""##),
            "outer implicit-black rect should recolor: {recolored_defs_mask}"
        );

        // R22-02: `fill="url(#currentColor)"` must NOT match `has_current_color` or rewrite to `url(##ff0000)`.
        let grad_named_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="currentColor"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="24" height="24" fill="url(#currentColor)"/></svg>"##;
        assert!(!has_current_color(grad_named_cc));
        assert!(!supports_color_adaptive(grad_named_cc));
        assert_eq!(recolor_adaptive(grad_named_cc, Rgb::new(255, 0, 0)), grad_named_cc);

        // R22-03: CSS class selector `.currentColor { fill: currentColor }` must preserve selector and recolor value.
        let class_named_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>.currentColor { fill: currentColor }</style><rect class="currentColor" width="24" height="24"/></svg>"##;
        assert!(has_current_color(class_named_cc));
        let recolored_class_cc = recolor(class_named_cc, Rgb::new(255, 0, 0));
        assert!(
            recolored_class_cc.contains(".currentColor { fill: #ff0000 }"),
            "selector .currentColor must stay intact: {recolored_class_cc}"
        );

        // R22-04: `recolor_data_uri` must not overwrite `<title>currentColor example</title>`.
        let uri_with_title = "data:image/svg+xml,%3Csvg%3E%3Ctitle%3EcurrentColor%20example%3C/title%3E%3Cpath%20fill='currentColor'%20d='M0%200H10V10Z'/%3E%3C/svg%3E";
        let recolored_uri = recolor_data_uri(uri_with_title, Rgb::new(255, 0, 0));
        assert!(
            recolored_uri.contains("%3Ctitle%3EcurrentColor%20example%3C/title%3E"),
            "title text inside data URI must stay intact: {recolored_uri}"
        );
        assert!(
            recolored_uri.contains("fill='%23ff0000'"),
            "fill='currentColor' inside data URI must recolor: {recolored_uri}"
        );

        // R22-05: Two-stage tolerance (`#202020` rect + `#101010` stop + implicit `#000` stop) must reject
        // monochrome normalization because `#202020` and `#000000` differ by 32 > 16.
        let two_stage_tol = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop stop-color="#101010"/><stop offset="1"/></linearGradient></defs><rect width="12" height="24" fill="#202020"/><rect x="12" width="12" height="24" fill="url(#g)"/></svg>"##;
        assert!(!supports_color_adaptive(two_stage_tol));

        // R23-01: `@keyframes currentColor` + `animation: currentColor 1s linear` must keep animation name intact.
        let anim_named_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes currentColor { from { opacity: 0 } to { opacity: 1 } } rect { animation: currentColor 1s linear }</style><rect width="24" height="24" fill="currentColor"/></svg>"##;
        let recolored_anim_cc = recolor_adaptive(anim_named_cc, Rgb::new(255, 0, 0));
        assert!(
            recolored_anim_cc.contains("animation: currentColor 1s linear"),
            "animation name currentColor must not be recolored: {recolored_anim_cc}"
        );
        assert!(
            recolored_anim_cc.contains(r##"fill="#ff0000""##),
            "fill currentColor must still recolor: {recolored_anim_cc}"
        );

        // R23-02: `<style>rect { fill:<![CDATA[currentColor]]>; }</style>` splits declaration across CDATA.
        let split_cdata_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect { fill:<![CDATA[currentColor]]>; }</style><rect width="24" height="24"/></svg>"##;
        assert!(has_current_color(split_cdata_cc));
        let recolored_cdata = recolor_adaptive(split_cdata_cc, Rgb::new(255, 0, 0));
        assert!(
            recolored_cdata.contains("<![CDATA[#ff0000]]>"),
            "CDATA currentColor inside color declaration must recolor: {recolored_cdata}"
        );

        // R23-03: `resolve_css_var_fallbacks` must not alter `<title>` or `<text>` content.
        let text_with_var = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><title>Example: var(--ink, red)</title><text x="0" y="12">var(--ink, red)</text><rect width="4" height="4" fill="currentColor"/></svg>"##;
        let recolored_var_text = recolor_adaptive(text_with_var, Rgb::new(255, 0, 0));
        assert!(
            recolored_var_text.contains("<title>Example: var(--ink, red)</title>"),
            "title text containing var() must remain untouched: {recolored_var_text}"
        );
        assert!(
            recolored_var_text.contains("<text x=\"0\" y=\"12\">var(--ink, red)</text>"),
            "SVG text containing var() must remain untouched: {recolored_var_text}"
        );
        assert!(
            recolored_var_text.contains(r##"fill="#ff0000""##),
            "paint currentColor must still recolor: {recolored_var_text}"
        );

        // R24-02: `currentColor` split across XML text + CDATA boundary inside `<style>` must recolor cleanly.
        let split_kw_cdata = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>rect { fill:current<![CDATA[Color]]>; }</style><rect width="12" height="12"/><circle cx="18" cy="6" r="4" fill="currentColor"/></svg>"##;
        assert!(has_current_color(split_kw_cdata));
        let recolored_split_kw = recolor_adaptive(split_kw_cdata, Rgb::new(255, 0, 0));
        assert!(
            roxmltree::Document::parse(&recolored_split_kw).is_ok(),
            "recolored split CDATA SVG must remain valid XML: {recolored_split_kw}"
        );
        assert!(
            !recolored_split_kw.contains("current") && recolored_split_kw.contains("fill:#ff0000"),
            "split currentColor inside <style> must recolor to #ff0000: {recolored_split_kw}"
        );

        // R24-03: Valid SVG presentation attributes like `stroke-linecap="var(--cap, round)"` must resolve fallbacks.
        let linecap_var = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 12H20" stroke="currentColor" stroke-width="4" stroke-linecap="var(--cap, round)"/></svg>"##;
        let recolored_linecap = recolor_adaptive(linecap_var, Rgb::new(255, 0, 0));
        assert!(
            recolored_linecap.contains(r#"stroke-linecap="round""#),
            "stroke-linecap var() fallback must resolve: {recolored_linecap}"
        );

        // R26-01: Unclosed `<![CDATA[` inside `<style>` must never panic in `supports_color_adaptive`
        // or `resolve_css_var_fallbacks`.
        for truncated in [
            "<svg><style><![CDATA[",
            "<svg><style><![CDATA[a",
            "<svg><style><![CDATA[ab",
            r#"<svg fill="var(--c, red)"><style><![CDATA["#,
        ] {
            assert!(!supports_color_adaptive(truncated));
            let _ = recolor_adaptive(truncated, Rgb::new(255, 0, 0));
        }

        // R26-09: `filter="drop-shadow(... currentColor)"` presentation attribute must recolor,
        // while `filter="url(#currentColor)"` stays intact.
        let filter_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="4" y="4" width="10" height="10" fill="currentColor" filter="drop-shadow(2px 2px 1px currentColor)"/></svg>"##;
        let recolored_filter = recolor_adaptive(filter_cc, Rgb::new(255, 0, 0));
        assert!(
            recolored_filter.contains(r##"filter="drop-shadow(2px 2px 1px #ff0000)""##),
            "filter presentation attribute currentColor must recolor: {recolored_filter}"
        );
        let filter_url = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="currentColor"/></defs><rect width="10" height="10" fill="red" filter="url(#currentColor)"/></svg>"##;
        assert!(!has_current_color(filter_url));
        assert_eq!(recolor_adaptive(filter_url, Rgb::new(0, 255, 0)), filter_url);

        // R27-01: Truncated non-ASCII opening tags must never panic on UTF-8 boundary slicing.
        for truncated_attr in [
            "<svg fill=\"currentColor蓝",
            "<svg fill=\"var(--c, 蓝",
            "<svg fill=\"currentColor",
        ] {
            let _ = supports_color_adaptive(truncated_attr);
            let _ = recolor_adaptive(truncated_attr, Rgb::new(255, 0, 0));
        }
        let valid_utf8_attr = r#"<svg fill="currentColor" aria-label="蓝"/>"#;
        assert!(has_current_color(valid_utf8_attr));
        let recolored_utf8_attr = recolor_adaptive(valid_utf8_attr, Rgb::new(255, 0, 0));
        assert!(
            recolored_utf8_attr.contains(r##"fill="#ff0000""##)
                && recolored_utf8_attr.contains(r#"aria-label="蓝""#),
            "valid UTF-8 attribute must stay intact while currentColor recolors: {recolored_utf8_attr}"
        );

        // R28-08: Prefixed SVG-namespaced `<s:style>` must resolve `currentColor` and `var()`
        // identically to `<style>`, while non-SVG `<x:style xmlns:x="http://example.com">` stays untouched.
        let prefixed_style = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><s:style>.ink { fill:currentColor }</s:style><rect class="ink" width="12" height="12"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#;
        let recolored_prefixed = recolor_adaptive(prefixed_style, Rgb::new(255, 0, 0));
        assert!(
            recolored_prefixed.contains(r##"<s:style>.ink { fill:#ff0000 }</s:style>"##)
                && recolored_prefixed.contains(r##"fill="#ff0000""##)
                && !recolored_prefixed.contains("currentColor"),
            "prefixed SVG <s:style> must recolor currentColor alongside element attributes: {recolored_prefixed}"
        );
        let prefixed_style_only = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><s:style>.ink { fill:var(--c, currentColor) }</s:style><rect class="ink" width="12" height="12"/></svg>"#;
        assert!(supports_color_adaptive(prefixed_style_only));
        assert!(
            recolor_adaptive(prefixed_style_only, Rgb::new(0, 255, 0))
                .contains(r##"<s:style>.ink { fill:#00ff00 }</s:style>"##)
        );
        let non_svg_style = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://example.com" viewBox="0 0 24 24"><metadata><x:style>.ink { fill:currentColor }</x:style></metadata><rect width="12" height="12" fill="red"/></svg>"#;
        assert!(!has_current_color(non_svg_style));
        assert_eq!(recolor_adaptive(non_svg_style, Rgb::new(0, 255, 0)), non_svg_style);

        // R29-09: XML character references (`&#32;`, `&#x20;`) in `style` attributes and `<style>` text
        // must decode before CSS scanning (not terminate declarations at `;`), while CDATA stays literal.
        for encoded in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="12" style="fill:&#32;currentColor"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="12" style="fill:&#x20;currentColor"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect { fill:&#32;currentColor }</style><rect width="12" height="12"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
        ] {
            let recolored = recolor_adaptive(encoded, Rgb::new(255, 0, 0));
            assert!(
                !recolored.contains("currentColor") && recolored.matches("#ff0000").count() == 2,
                "XML char ref must not split CSS declaration: {recolored}"
            );
        }
        // Inside CDATA, `&#32;` is literal text (so `;` terminates the declaration in CSS) and must NOT be XML-decoded.
        let cdata_literal = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style><![CDATA[rect { fill:&#32;currentColor }]]></style><rect width="12" height="12" fill="red"/></svg>"#;
        assert!(!has_current_color(cdata_literal));

        // R30-10: XML character references in SMIL `attributeName` (`f&#105;ll`, `f&#x69;ll`)
        // and `xmlns:s="http://www.w3.org/2000/s&#118;g"` must decode before filtering.
        for smil_encoded in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="12"><set attributeName="f&#105;ll" to="currentColor" begin="0s" dur="1s"/></rect><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="12"><set attributeName="f&#x69;ll" to="currentColor" begin="0s" dur="1s"/></rect><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
        ] {
            let recolored = recolor_adaptive(smil_encoded, Rgb::new(255, 0, 0));
            assert!(
                !recolored.contains("currentColor") && recolored.matches("#ff0000").count() == 2,
                "encoded SMIL attributeName must decode to fill and recolor `to`: {recolored}"
            );
        }
        let encoded_ns = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/s&#118;g" viewBox="0 0 24 24"><s:style>rect { fill:currentColor }</s:style><rect width="12" height="12"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#;
        let recolored_enc_ns = recolor_adaptive(encoded_ns, Rgb::new(255, 0, 0));
        assert!(
            !recolored_enc_ns.contains("currentColor")
                && recolored_enc_ns.matches("#ff0000").count() == 2,
            "encoded SVG namespace URI must decode before recognizing <s:style>: {recolored_enc_ns}"
        );

        // R31-03: Leading zeros in valid XML numeric character references (`&#000000105;`, `&#x000000076;`)
        // must decode cleanly, while out-of-range / surrogate / unclosed refs remain rejected.
        for padded_svg in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="12" height="12"><set attributeName="f&#000000105;ll" to="currentColor" dur="1s"/></rect><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/s&#x000000076;g" viewBox="0 0 24 24"><s:style>rect { fill:&#000000032;currentColor }</s:style><rect width="12" height="12"/><circle cx="18" cy="18" r="4" fill="currentColor"/></svg>"#,
        ] {
            let recolored = recolor_adaptive(padded_svg, Rgb::new(255, 0, 0));
            assert!(
                !recolored.contains("currentColor") && recolored.matches("#ff0000").count() == 2,
                "leading-zero XML char ref must decode: {recolored}"
            );
        }
        assert_eq!(decode_xml_attr_cow("&#000000035;&#x000000023;").as_ref(), "##");
        assert_eq!(decode_xml_attr_cow("&#xD800;&#x110000;&#0;&#35").as_ref(), "&#xD800;&#x110000;&#0;&#35");

        // R33-01 (P1): Unicode XML namespace prefixes (`<图:g>`, `<中文前缀:rect>`) must never panic
        // during monochrome normalization or adaptive recoloring and must remain valid XML.
        for unicode_ns_svg in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:图="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><图:g><rect width="24" height="24" fill="black"/></图:g></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:中文前缀="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><中文前缀:g><中文前缀:rect width="24" height="24" fill="black"/></中文前缀:g></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><s:g><rect width="24" height="24" fill="black"/></s:g></svg>"#,
        ] {
            let norm = normalize_monochrome(unicode_ns_svg).expect("valid monochrome SVG");
            assert!(
                norm.contains("currentColor") && roxmltree::Document::parse(&norm).is_ok(),
                "R33-01 normalized XML must be valid and use currentColor: {norm}"
            );
            let recolored = recolor_adaptive(unicode_ns_svg, Rgb::new(255, 0, 0));
            assert!(
                recolored.contains("#ff0000") && roxmltree::Document::parse(&recolored).is_ok(),
                "R33-01 recolored XML must be valid and use #ff0000: {recolored}"
            );
        }

        // R33-02: `<style>stop[stop-color] { stop-opacity:0 }</style>` must NOT be activated by
        // injecting default `stop-color` onto implicit-black `<stop>` elements.
        let stop_attr_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>stop[stop-color] { stop-opacity:0 }</style><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        let recolored_stop = recolor_adaptive(stop_attr_sel, Rgb::new(255, 0, 0));
        assert!(
            !recolored_stop.contains("stop-color="),
            "R33-02: must not inject stop-color when stylesheet selects [stop-color]: {recolored_stop}"
        );
        // Without `[stop-color]` selector, implicit-black gradient still normalizes & recolors cleanly.
        let normal_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        let recolored_grad = recolor_adaptive(normal_grad, Rgb::new(255, 0, 0));
        assert!(
            recolored_grad.matches("#ff0000").count() == 2,
            "R33-02 control: normal implicit-black gradient still recolors: {recolored_grad}"
        );

        // R34-01 & R35-11: Namespace-qualified and CSS-escaped attribute selectors
        // (`[|stop-color]`, `[*|stop-color]`, `[stop\-color]`, `[stop\2d color]`) and nested
        // `@media { stop[stop-color] }` must also block injecting default `stop-color`.
        for ns_sel in [
            "stop[|stop-color] { stop-opacity:0 }",
            "stop[*|stop-color] { stop-opacity:0 }",
            r"stop[stop\-color] { stop-opacity:0 }",
            r"stop[stop\2d color] { stop-opacity:0 }",
            "@media all { stop[stop-color] { stop-opacity:0 } }",
        ] {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>{ns_sel}</style><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##
            );
            let recolored = recolor_adaptive(&svg, Rgb::new(255, 0, 0));
            assert!(
                !recolored.contains("stop-color="),
                "R34-01/R35-11 ({ns_sel}): must not inject stop-color: {recolored}"
            );
        }

        // R35-10: Existing `stop-color="black"` must NOT be rewritten to `#ff0000` when
        // stylesheet contains `stop[stop-color^="#"] { stop-opacity:0 }`.
        let explicit_stop_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>stop[stop-color^="#"] { stop-opacity:0 }</style><defs><linearGradient id="g"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="black"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        let recolored_exp_stop = recolor_adaptive(explicit_stop_sel, Rgb::new(255, 0, 0));
        assert!(
            recolored_exp_stop.contains(r#"stop-color="black""#)
                && !recolored_exp_stop.contains("#ff0000"),
            "R35-10: must not rewrite stop-color=black into #ff0000 under [stop-color^=\"#\"]: {recolored_exp_stop}"
        );

        // R36-11 & R36-12: Hex CSS escapes with terminating whitespace (`#a\2e b`, `#a\00002eb`)
        // and unquoted escaped attribute values (`[data-key=a\2e b]`, `[data-key=a\2e b i]`)
        // must match the exact decoded identifier without splitting on the terminating space.
        let esc_doc_xml = r#"<svg xmlns="http://www.w3.org/2000/svg"><g id="a"><rect id="a.b" class="c.d" data-key="a.b"/></g></svg>"#;
        let esc_doc = roxmltree::Document::parse(esc_doc_xml).unwrap();
        let esc_rect = esc_doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "rect")
            .unwrap();
        assert_eq!(selector_specificity_if_matches_ns(r"#a\2e b", esc_rect, None), Some((1, 0, 0)));
        assert_eq!(selector_specificity_if_matches_ns(r"#a\00002eb", esc_rect, None), Some((1, 0, 0)));
        assert_eq!(selector_specificity_if_matches_ns(r".c\2e d", esc_rect, None), Some((0, 1, 0)));
        assert_eq!(selector_specificity_if_matches_ns(r"#a #a\2e b", esc_rect, None), Some((2, 0, 0)));
        assert_eq!(selector_specificity_if_matches_ns(r"rect[data-key=a\2e b]", esc_rect, None), Some((0, 1, 1)));
        assert_eq!(selector_specificity_if_matches_ns(r"rect[data-key=A\2e B i]", esc_rect, None), Some((0, 1, 1)));
        assert_eq!(selector_specificity_if_matches_ns(r"rect[data-key=A\2e B s]", esc_rect, None), None);
        assert_eq!(selector_specificity_if_matches_ns(r"rect[data-key=a\2e b extra]", esc_rect, None), None);

        // R36-15: Direct `currentColor` / `current&#67;olor` recoloring must NOT rewrite
        // `stop-color` to `#ff0000` when `stop[stop-color^="#"] { stop-opacity:0 }` is present;
        // instead inject root `color="#ff0000"` when safe, or preserve original when blocked.
        for stop_cc in [
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>stop[stop-color^="#"] { stop-opacity:0 }</style><defs><linearGradient id="g"><stop offset="0" stop-color="current&#67;olor"/><stop offset="1" stop-color="current&#67;olor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>stop[stop-color^="#"] { stop-opacity:0 }</style><defs><linearGradient id="g"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##,
        ] {
            assert!(supports_color_adaptive(stop_cc));
            let recolored_cc = recolor_adaptive(stop_cc, Rgb::new(255, 0, 0));
            assert!(
                roxmltree::Document::parse(&recolored_cc).is_ok(),
                "R36-15 output must be valid XML: {recolored_cc}"
            );
            assert!(
                recolored_cc.contains(r##"color="#ff0000""##)
                    && !recolored_cc.contains(r##"stop-color="#ff0000""##),
                "R36-15: must tint via root color=\"#ff0000\" without mutating stop-color: {recolored_cc}"
            );
        }
        // When both `[color]` and `[style]` selectors block safe root injection, preserve original.
        let blocked_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>stop[stop-color^="#"] { stop-opacity:0 } svg[color], svg[style] { display:none }</style><defs><linearGradient id="g"><stop offset="0" stop-color="current&#67;olor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        assert!(!supports_color_adaptive(blocked_cc));
        assert_eq!(recolor_adaptive(blocked_cc, Rgb::new(255, 0, 0)), blocked_cc);
        // Unrelated attribute selector still allows direct `currentColor` replacement.
        let unrelated_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[data-x] { opacity:0.5 }</style><defs><linearGradient id="g"><stop offset="0" stop-color="current&#67;olor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
        let recolored_unrel = recolor_adaptive(unrelated_cc, Rgb::new(255, 0, 0));
        assert!(
            recolored_unrel.contains(r##"stop-color="#ff0000""##),
            "R36-15 control: unrelated attr selector still replaces directly: {recolored_unrel}"
        );

        // R37-10: XML character references for `[` (`&#91;`, `&#x5b;`) inside `<style>` must not
        // bypass direct `currentColor` attribute-selector protection.
        for entity_sel in [
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect&#91;fill^="#"] { display:none }</style><rect width="24" height="24" fill="current&#67;olor"/></svg>"##,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect&#x5b;fill^="#"] { display:none }</style><rect width="24" height="24" fill="currentColor"/></svg>"##,
        ] {
            assert!(supports_color_adaptive(entity_sel));
            let recolored = recolor_adaptive(entity_sel, Rgb::new(255, 0, 0));
            assert!(
                roxmltree::Document::parse(&recolored).is_ok()
                    && recolored.contains(r##"color="#ff0000""##)
                    && !recolored.contains(r##"fill="#ff0000""##),
                "R37-10: entity-encoded attr selector must tint via root color without mutating fill: {recolored}"
            );
        }

        // R38-10: CSS-escaped inline `c\6flor:blue` / `c\00006flor:blue` declares `color`, so
        // root `color` injection cannot override it; `supports_color_adaptive` must return false
        // and `recolor_adaptive` must preserve the original markup untouched.
        for escaped_color in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[fill] { opacity:1 }</style><rect width="24" height="24" fill="currentColor" style="c\6flor:blue"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[fill] { opacity:1 }</style><rect width="24" height="24" fill="currentColor" style="c\00006flor:blue"/></svg>"#,
        ] {
            assert!(
                !supports_color_adaptive(escaped_color),
                "R38-10: escaped inline color declaration must block root injection: {escaped_color}"
            );
            assert_eq!(
                recolor_adaptive(escaped_color, Rgb::new(255, 0, 0)),
                escaped_color
            );
        }

        // R39-10: CSS-escaped paint property (`f\69ll:currentColor`) must be recognized as color-capable.
        let r39_10 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" style="f\69ll:currentColor"/></svg>"##;
        assert!(supports_color_adaptive(r39_10));
        assert!(
            recolor_adaptive(r39_10, Rgb::new(255, 0, 0)).contains(r##"f\69ll:#ff0000"##),
            "R39-10: escaped fill:currentColor must recolor"
        );

        // R39-11: `all:initial` resets inherited `color`, blocking root `color` injection.
        let r39_11 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[fill] { opacity:1 } rect { all:initial }</style><rect width="24" height="24" fill="currentColor"/></svg>"##;
        assert!(!supports_color_adaptive(r39_11));
        assert_eq!(recolor_adaptive(r39_11, Rgb::new(255, 0, 0)), r39_11);

        // R40-05: Static fill inside `@media all` must be accounted for in monochrome analysis.
        let r40_05 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@media all { rect { fill: #ff0000; } }</style><rect width="24" height="24"/></svg>"##;
        assert!(
            !supports_color_adaptive(r40_05),
            "R40-05: colored fill inside @media all must not be treated as implicit monochrome black"
        );

        // SR-1: Selector with `{}` inside an attribute value (`rect[data-json="{}"][style]`) must
        // still be detected as mentioning `[style]` without being misrouted as a stylesheet.
        let sr_1 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>rect[data-json="{}"][style] { opacity: 0.5 }</style><rect width="24" height="24" data-json="{}" fill="#000000"/></svg>"##;
        assert!(
            supports_color_adaptive(sr_1),
            "SR-1: monochrome icon with [style] selector should still work via attribute rewrite"
        );
        assert!(selector_mentions_attr_ns(r#"rect[data-json="{}"][style]"#, "style", None));

        // R42-02: Unquoted `animation-name: none` must NOT bind to `@keyframes "none"`.
        let r42_02_none = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "none"{to{fill:red}} rect{animation-name:none}</style><rect width="24" height="24" fill="white"/></svg>"#;
        assert!(
            is_white_only_svg(r42_02_none),
            "R42-02: unquoted animation-name:none must not trigger @keyframes \"none\""
        );
        let r42_02_quoted = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "none"{to{fill:red}} rect{animation-name:"none"}</style><rect width="24" height="24" fill="white"/></svg>"#;
        assert!(
            !is_white_only_svg(r42_02_quoted),
            "R42-02 control: quoted animation-name:\"none\" must trigger @keyframes \"none\""
        );
    }

    #[test]
    fn round23_split_mixed_regressions() {
        let blend_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <rect width="20" height="10" fill="currentColor"/>
            <rect width="10" height="10" fill="red" style="mix-blend-mode:multiply"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(blend_svg).is_none(),
            "mix-blend-mode must refuse mixed layer splitting"
        );

        let url_fb_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10">
            <defs><linearGradient id="g"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs>
            <rect width="10" height="10" fill="currentColor"/>
            <rect x="10" width="10" height="10" fill="url(#g) red"/>
            <rect x="20" width="10" height="10" fill="red"/>
        </svg>"##;
        let url_split = split_mixed_current_color_layers(url_fb_svg).expect("split url fallback");
        assert!(
            url_split.leaves[0].0 && url_split.leaves[0].1.contains("url(#g)"),
            "url(#g) with fallback must stay in currentColor layer"
        );

        let kw_split_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10">
            <rect width="10" height="10" fill="currentColor"/>
            <rect x="10" width="10" height="10" style="color:unset;fill:currentColor"/>
            <g fill-opacity="0" visibility="hidden"><rect x="20" width="10" height="10" fill="green" style="fill-opacity:initial;visibility:initial"/></g>
            <rect x="30" width="10" height="10" fill="red"/>
        </svg>"##;
        let kw_split = split_mixed_current_color_layers(kw_split_svg).expect("split keywords");
        assert!(
            kw_split.leaves[0].0 && kw_split.leaves[0].1.contains("x=\"10\""),
            "color:unset must preserve currentColor layer"
        );
        assert!(
            kw_split
                .leaves
                .iter()
                .any(|(is_cc, svg)| !is_cc && svg.contains("x=\"20\"")),
            "fill-opacity:initial + visibility:initial must keep child visible"
        );
    }

    #[test]
    fn round24_split_mixed_regressions() {
        // 1. Deeply nested `<g display="none">` must not stack overflow in split_mixed_current_color_layers.
        let deep_hidden = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="10" height="20" fill="currentColor"/><rect x="10" width="10" height="20" fill="red"/><g display="none">{}</g></svg>"##,
            "<g>".repeat(1000) + &"</g>".repeat(1000)
        );
        assert!(
            split_mixed_current_color_layers(&deep_hidden).is_some(),
            "deep display:none subtree must not overflow or fail split"
        );

        // 2. `opacity: unset` (non-inherited) resets opacity to 1.0 over `opacity="0"` presentation attr.
        let op_unset = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10"><rect width="10" height="10" fill="currentColor"/><rect x="10" width="10" height="10" fill="red" opacity="0" style="opacity:unset"/></svg>"##;
        let op_split = split_mixed_current_color_layers(op_unset).expect("split opacity:unset");
        assert!(
            op_split.leaves.iter().any(|(is_cc, svg)| !is_cc && svg.contains("x=\"10\"")),
            "opacity:unset must override opacity=0 and preserve red rect"
        );

        // 3. Overlapping mixed children under `userSpaceOnUse` clip-path refuse split (preventing AA double-clip).
        let overlap_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><defs><clipPath id="c" clipPathUnits="userSpaceOnUse"><path d="M0 0 L32 32 L0 32 Z"/></clipPath></defs><g clip-path="url(#c)"><rect width="32" height="32" fill="currentColor"/><rect width="32" height="32" fill="red"/></g></svg>"##;
        assert!(
            split_mixed_current_color_layers(overlap_clip).is_none(),
            "overlapping mixed shapes under userSpaceOnUse clip-path must refuse splitting"
        );

        // 4. Alpha mask referencing a `<pattern>` whose contents use a luminance mask with `currentColor` must refuse split.
        let pat_alpha_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
            <defs>
                <mask id="lm"><rect width="20" height="20" fill="currentColor"/></mask>
                <pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="white" mask="url(#lm)"/></pattern>
                <mask id="am" mask-type="alpha"><rect width="20" height="20" fill="url(#p)"/></mask>
            </defs>
            <rect width="10" height="20" fill="currentColor"/>
            <rect x="10" width="10" height="20" fill="red" mask="url(#am)"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(pat_alpha_mask).is_none(),
            "alpha mask with pattern containing currentColor luminance mask must refuse splitting"
        );
    }

    #[test]
    fn round25_split_mixed_regressions() {
        // 1. Paint server inside an unvisited `opacity="0"` wrapper must be preserved in split layers.
        let hidden_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <g opacity="0"><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></g>
            <rect width="10" height="10" fill="currentColor"/>
            <rect x="10" width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let hg_split = split_mixed_current_color_layers(hidden_grad).expect("split hidden gradient");
        assert!(
            hg_split
                .leaves
                .iter()
                .any(|(is_cc, svg)| !is_cc && svg.contains(r##"id="g""##)),
            "linearGradient inside opacity=0 group must be retained in split layer"
        );

        // 2. `paint-order: unset` inherits parent `paint-order: stroke` (stroke behind fill).
        let po_unset = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" paint-order="stroke">
            <rect x="4" y="4" width="12" height="12" fill="currentColor" stroke="red" stroke-width="4" style="paint-order:unset"/>
        </svg>"##;
        let po_split = split_mixed_current_color_layers(po_unset).expect("split paint-order:unset");
        assert!(
            po_split.leaves.len() == 2 && !po_split.leaves[0].0 && po_split.leaves[1].0,
            "paint-order:unset must inherit stroke-first order (fixed stroke before currentColor fill)"
        );

        // 3. Clipped single-leaf mixed fill+stroke must refuse split to prevent clip-edge AA halo.
        let clipped_leaf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
            <defs><clipPath id="c" clipPathUnits="userSpaceOnUse"><path d="M0 0 L32 32 L0 32 Z"/></clipPath></defs>
            <rect width="32" height="32" fill="currentColor" stroke="red" stroke-width="6" clip-path="url(#c)"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(clipped_leaf).is_none(),
            "clipped mixed fill+stroke leaf must refuse splitting"
        );
    }

    #[test]
    fn round26_split_mixed_regressions() {
        // 1. `<switch>` must refuse mixed splitting.
        let sw_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><switch><rect width="20" height="20" fill="currentColor"/><rect width="20" height="20" fill="red"/></switch></svg>"##;
        assert!(
            split_mixed_current_color_layers(sw_svg).is_none(),
            "<switch> must refuse mixed layer splitting"
        );

        // 2. Mask inside `<g opacity="0">` using `currentColor` must still refuse mixed splitting.
        let zero_anc_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
            <defs><g opacity="0"><mask id="m" mask-type="luminance"><rect width="20" height="20" fill="currentColor"/></mask></g></defs>
            <rect width="20" height="20" fill="currentColor" mask="url(#m)"/>
            <rect x="20" width="20" height="20" fill="red"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(zero_anc_mask).is_none(),
            "mask inside opacity=0 defs group must still detect currentColor dependence"
        );

        // 3. `feDisplacementMap` with `in2` whose alpha depends on SourceGraphic RGB must refuse splitting.
        let disp_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
            <defs><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="20" height="20">
                <feFlood flood-color="white" x="0" y="0" width="10" height="20" result="w"/>
                <feColorMatrix in="SourceGraphic" type="luminanceToAlpha" result="l"/>
                <feDisplacementMap in="w" in2="l" scale="8" xChannelSelector="A" yChannelSelector="A"/>
                <feColorMatrix type="luminanceToAlpha" result="d"/>
                <feComposite in="SourceGraphic" in2="d" operator="in"/>
            </filter></defs>
            <rect width="20" height="20" fill="currentColor" filter="url(#f)"/>
            <rect x="20" width="20" height="20" fill="red"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(disp_filter).is_none(),
            "feDisplacementMap with luminance-dependent in2 must refuse mixed splitting"
        );
    }

    #[test]
    fn round27_split_mixed_regressions() {
        // 1. Luminance mask with `fill="url(#g) red"` where `#g` uses `currentColor` must refuse split.
        let mask_url_fb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <defs>
                <linearGradient id="g"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient>
                <mask id="m"><rect width="10" height="10" fill="url(#g) red"/></mask>
            </defs>
            <rect width="10" height="10" fill="currentColor" mask="url(#m)"/>
            <rect x="10" width="10" height="10" fill="red"/>
        </svg>"##;
        assert!(
            split_mixed_current_color_layers(mask_url_fb).is_none(),
            "luminance mask with url(#g) fallback gradient using currentColor must refuse split"
        );

        // 2. Marker inside `<defs opacity="0">` with red fill must not be skipped as pure currentColor.
        let defs_op0_marker = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
            <defs opacity="0"><marker id="m" markerWidth="8" markerHeight="8" markerUnits="userSpaceOnUse"><rect width="8" height="8" fill="red"/></marker></defs>
            <line x1="2" y1="10" x2="30" y2="10" stroke="currentColor" marker-end="url(#m)"/>
        </svg>"##;
        assert!(
            !is_pure_current_color_svg(defs_op0_marker),
            "marker inside defs opacity=0 with red rect must not classify as pure currentColor"
        );

        // 3. Duplicate `paint-order="stroke stroke"` is invalid -> defaults to fill-first.
        let dup_po = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <rect x="6" y="6" width="20" height="20" fill="currentColor" stroke="red" stroke-width="8" paint-order="stroke stroke"/>
        </svg>"##;
        let dpo_split = split_mixed_current_color_layers(dup_po).expect("split invalid paint-order");
        assert!(
            dpo_split.leaves[0].0 && !dpo_split.leaves[1].0,
            "invalid paint-order='stroke stroke' must fall back to default fill-first"
        );

        // 4. Invalid `opacity="0 %"` (space before `%`) must be ignored, preserving blue rect.
        let bad_pct_op = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10">
            <rect width="10" height="10" fill="currentColor"/>
            <rect x="10" width="10" height="10" fill="red"/>
            <rect x="20" width="10" height="10" fill="blue" opacity="0 %"/>
        </svg>"##;
        let bpo_split = split_mixed_current_color_layers(bad_pct_op).expect("split invalid opacity");
        assert!(
            bpo_split.leaves.iter().any(|(_, svg)| svg.contains("blue")),
            "invalid opacity='0 %' must not drop blue rect"
        );
    }

    #[test]
    fn round28_split_mixed_regressions() {
        // 1. CSS var fallback must not rewrite SMIL non-style attribute (`class`).
        let smil_class = r##"<svg xmlns="http://www.w3.org/2000/svg" fill="currentColor"><style>.red{fill:red}</style><rect width="16" height="16"><set attributeName="class" to="var(--x,red)" dur="1s"/></rect></svg>"##;
        assert!(
            resolve_css_var_fallbacks(smil_class).contains(r#"to="var(--x,red)""#),
            "SMIL attributeName=class must not expand var()"
        );

        // 2. Nested var() fallback with escaped comma in custom property name.
        let esc_comma = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="16" height="16" fill="var(--a,var(--b\,c,currentColor))"/></svg>"##;
        let rec_ec = recolor_adaptive(esc_comma, Rgb::new(255, 0, 0));
        assert!(rec_ec.contains(r##"fill="#ff0000""##), "escaped comma in nested var() must resolve to #ff0000: {rec_ec}");

        // 3. Escaped punctuation before currentColor inside custom property name stays untouched.
        let esc_var_cc = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="16" height="16" style="--brand\:currentColor:blue;fill:var(--brand\:currentColor)"/></svg>"##;
        assert_eq!(recolor_adaptive(esc_var_cc, Rgb::new(255, 0, 0)), esc_var_cc);

        // 4. DOCTYPE internal subset comment with apostrophe does not break ensure_view_box.
        let dt_svg = "<!DOCTYPE svg [\n  <!-- author's icon -->\n]>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\"><rect width=\"24\" height=\"24\"/></svg>";
        assert!(ensure_view_box(dt_svg).contains(r#"viewBox="0 0 24 24""#));

        // 5. Gradient stop with `stop-color="inherit"` inherits parent's `currentColor`.
        let grad_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10">
            <defs><linearGradient id="g" stop-color="currentColor"><stop stop-color="inherit"/></linearGradient></defs>
            <rect width="10" height="10" fill="url(#g)"/>
            <rect x="10" width="10" height="10" fill="red"/>
            <rect x="20" width="10" height="10" fill="currentColor"/>
        </svg>"##;
        let gi_split = split_mixed_current_color_layers(grad_inh).expect("split inherited stop-color");
        let flags: Vec<bool> = gi_split.leaves.iter().map(|(cc, _)| *cc).collect();
        assert_eq!(flags, vec![true, false, true]);

        // 6. `<image filter="url(#f)">` inside luminance mask with `flood-color="currentColor"` refuses split.
        let mask_img_flt = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <defs>
                <filter id="f"><feFlood flood-color="currentColor"/></filter>
                <mask id="m"><image width="10" height="10" filter="url(#f)" href="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs="/></mask>
            </defs>
            <rect width="10" height="10" fill="currentColor" mask="url(#m)"/>
            <rect x="10" width="10" height="10" fill="red"/>
        </svg>"##;
        assert!(split_mixed_current_color_layers(mask_img_flt).is_none());

        // 7. `[style]` attribute selector refuses mixed split.
        let style_attr_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20">
            <style>path[style] { fill-rule: evenodd }</style>
            <path fill="red" d="M0 0H20V20H0Z M5 5H15V15H5Z"/>
            <rect x="20" width="10" height="20" fill="currentColor"/>
        </svg>"##;
        assert!(split_mixed_current_color_layers(style_attr_sel).is_none());

        // 8. 65-nested `<g opacity="0">` containing gradient definition preserves gradient during split.
        let deep_grad = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><g opacity="0">{}<linearGradient id="g"><stop stop-color="red"/></linearGradient>{}</g><rect width="10" height="10" fill="url(#g) blue"/><rect x="10" width="10" height="10" fill="currentColor"/></svg>"##,
            "<g>".repeat(65),
            "</g>".repeat(65),
        );
        let dg_split = split_mixed_current_color_layers(&deep_grad).expect("split deep grad");
        assert!(
            dg_split.leaves[0].1.contains(r#"id="g""#),
            "65-deep inert gradient definition must be preserved"
        );
    }

    #[test]
    fn round29_svg_css_and_split_regressions() {
        // 1. `@property --brand` with initial-value prevents expanding var(--brand, currentColor).
        let at_prop = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>@property --brand { syntax: "*"; inherits: false; initial-value: red; }</style><rect width="24" height="24" fill="var(--brand,currentColor)"/></svg>"##;
        let rec_ap = recolor_adaptive(at_prop, Rgb::new(0, 0, 255));
        assert!(rec_ap.contains("var(--brand,currentColor)"), "@property registered var must not expand fallback: {rec_ap}");

        // 2. Defined CSS custom property with unused currentColor fallback does not claim adaptive support.
        let def_var = r##"<svg xmlns="http://www.w3.org/2000/svg" style="--ink:red"><rect width="24" height="24" fill="var(--ink,currentColor)"/></svg>"##;
        assert!(!supports_color_adaptive(def_var), "defined --ink:red with unused currentColor fallback must not report adaptive support");

        // 3. ensure_view_box preserves markup when `<style>` contains `[viewBox]` attribute selector.
        let vb_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><style>svg[viewBox] rect { display:none }</style><rect width="24" height="24" fill="red"/></svg>"##;
        assert_eq!(ensure_view_box(vb_sel), vb_sel, "ensure_view_box must not activate svg[viewBox] rule");

        // 4. split_mixed_current_color_layers preserves ancestor `svg { fill:white !important }` inherited into `<defs><mask>`.
        let anc_imp_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" style="fill:black"><style>svg { fill:white !important }</style><defs><mask id="m"><rect width="50" height="50"/></mask></defs><rect width="50" height="50" fill="currentColor" mask="url(#m)"/><rect x="50" width="50" height="50" fill="red"/></svg>"##;
        let aim_split = split_mixed_current_color_layers(anc_imp_mask).expect("split ancestor !important mask");
        assert!(
            aim_split.leaves[0].1.contains("fill:white"),
            "inert <defs> must bake inherited !important fill:white: {}",
            aim_split.leaves[0].1
        );

        // 5. split_mixed_current_color_layers keeps display:none sibling stub for `.anchor + .accent`.
        let disp_sib = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><style>.anchor + .accent { fill:red }</style><rect width="50" height="50" fill="currentColor"/><rect class="anchor" display="none" width="1" height="1"/><rect class="accent" x="50" width="50" height="50" fill="blue"/></svg>"##;
        let ds_split = split_mixed_current_color_layers(disp_sib).expect("split display:none sibling");
        assert!(
            ds_split.leaves[1].1.contains(r#"class="anchor""#),
            "display:none .anchor must remain as hidden stub for .anchor + .accent: {}",
            ds_split.leaves[1].1
        );
    }

    #[test]
    fn round30_svg_var_scope_data_uri_viewbox_and_split_regressions() {
        // 1. Inline `--ink` on sibling `<g>` does not block fallback resolution on outside `<rect>`.
        let scoped_var = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><g style="--ink:blue"><rect width="10" height="10" fill="var(--ink,currentColor)"/></g><rect x="10" width="10" height="10" fill="var(--ink,currentColor)" stroke="currentColor"/></svg>"##;
        let rec_sv = recolor_adaptive(scoped_var, Rgb::new(255, 0, 0));
        assert!(rec_sv.contains(r#"fill="var(--ink,currentColor)""#), "scoped <g> rect must keep var(--ink,...): {rec_sv}");
        assert!(rec_sv.contains(r##"fill="#ff0000""##), "outside rect must resolve fallback to #ff0000: {rec_sv}");

        // 2. recolor_data_uri resolves undefined var(--ink, currentColor) fallback.
        let uri = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_uri = recolor_data_uri(uri, Rgb::new(255, 0, 0));
        assert!(rec_uri.contains("%23ff0000"), "recolor_data_uri must resolve undefined var() fallback to %23ff0000: {rec_uri}");

        // 3. ensure_view_box respects inline CSS `style="width:24px;height:24px"` overriding XML 48x48.
        let css_dim = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" style="width:24px;height:24px"><rect width="24" height="24" fill="red"/></svg>"##;
        let vb_out = ensure_view_box(css_dim);
        assert!(vb_out.contains(r#"viewBox="0 0 24 24""#), "ensure_view_box must use inline CSS 24x24: {vb_out}");

        // 4. Inert `#tile { fill: inherit !important }` preserves `fill:inherit` for `<use>` instances.
        let use_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><style>#tile { fill: inherit !important }</style><defs fill="black"><rect id="tile" width="20" height="20"/><mask id="m"><use href="#tile" fill="white"/></mask></defs><rect width="20" height="20" fill="currentColor" mask="url(#m)"/><rect x="20" width="20" height="20" fill="red"/></svg>"##;
        let ui_split = split_mixed_current_color_layers(use_inh).expect("split use inherit");
        assert!(ui_split.leaves[0].1.contains("fill:inherit"), "#tile must bake fill:inherit, not fill:black: {}", ui_split.leaves[0].1);

        // 5. Inherited font-relative `stroke-width="1em"` is not re-baked onto child with different `font-size`.
        let em_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="120"><style>rect { stroke: red !important }</style><g font-size="10px" stroke-width="1em"><rect x="30" y="30" width="60" height="60" font-size="40px" fill="currentColor"/></g></svg>"##;
        let es_split = split_mixed_current_color_layers(em_sw).expect("split em stroke-width");
        assert!(!es_split.leaves[1].1.contains("stroke-width:1em;"), "must not bake inherited 1em onto child rect: {}", es_split.leaves[1].1);
    }

    #[test]
    fn round31_svg_data_uri_fragment_use_var_and_split_regressions() {
        // 1. recolor_data_uri preserves trailing `#fragment` outside percent-encoded SVG payload.
        let frag_uri = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E#v";
        let rec_frag = recolor_data_uri(frag_uri, Rgb::new(255, 0, 0));
        assert!(rec_frag.ends_with("#v"), "recolor_data_uri must keep #v fragment unencoded: {rec_frag}");
        assert!(!rec_frag.contains("%23v"), "recolor_data_uri must not percent-encode #v into SVG: {rec_frag}");
        assert!(rec_frag.contains("%23ff0000"), "recolor_data_uri must recolor fallback to %23ff0000: {rec_frag}");

        // 2. Non-`<defs>` element targeted by `<use style="--ink:red">` keeps `var(--ink,currentColor)`.
        let use_var = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect id="r" width="10" height="10" fill="var(--ink,currentColor)"/><use href="#r" x="10" style="--ink:blue"/></svg>"##;
        let rec_uv = recolor_adaptive(use_var, Rgb::new(255, 0, 0));
        assert!(rec_uv.contains(r#"fill="var(--ink,currentColor)""#), "<use>-referenced rect must keep var(--ink,currentColor): {rec_uv}");

        // 3. `visibility="hidden"` leaf inside `clipPathUnits="objectBoundingBox"` refuses split cleanly.
        let hidden_obb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect width="0.5" height="1"/></clipPath></defs><g clip-path="url(#c)"><rect width="50" height="50" fill="currentColor"/><rect x="50" width="50" height="50" fill="red"/><rect x="100" width="100" height="50" visibility="hidden" fill="blue"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(hidden_obb).is_none(), "hidden leaf under OBB clipPath must decline split");

        // 4. `alpha_mask_subtree_uses_external_current_color` handles `url(#p) fallback` syntax.
        let pat_fb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><mask id="lm"><rect width="10" height="10" fill="currentColor"/></mask><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="white" mask="url(#lm)"/></pattern><mask id="m" mask-type="alpha"><rect width="20" height="20" fill="url(#p) red"/></mask></defs><rect width="20" height="20" fill="blue" mask="url(#m)"/><rect width="5" height="5" fill="currentColor"/></svg>"##;
        assert!(split_mixed_current_color_layers(pat_fb).is_none(), "alpha mask referencing url(#p) with fallback whose pattern uses luminance currentColor mask must decline split");

        // 5. `style="stroke-width:inherit"` on child inheriting `1em` is preserved when `baked.stroke_width` is `None`.
        let inh_em = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="120"><style>rect { stroke: red !important }</style><g font-size="10px" stroke-width="1em"><rect x="30" y="30" width="60" height="60" font-size="40px" stroke-width="0" style="stroke-width:inherit" fill="currentColor"/></g></svg>"##;
        let inh_split = split_mixed_current_color_layers(inh_em).expect("split inherit em stroke-width");
        assert!(inh_split.leaves[1].1.contains("stroke-width:inherit"), "must preserve inline stroke-width:inherit when baked.stroke_width is None: {}", inh_split.leaves[1].1);
    }

    #[test]
    fn round32_svg_selector_var_scope_attr_selector_and_split_regressions() {
        // 1. Unmatched CSS rule `.other { --ink: blue }` does not block `var(--ink,currentColor)` fallback.
        let dead_rule = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3E.other%7B--ink:blue%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_dead = recolor_data_uri(dead_rule, Rgb::new(255, 0, 0));
        assert!(rec_dead.contains("%23ff0000"), "unmatched .other rule must not block fallback expansion: {rec_dead}");

        // 2. Attribute selector protecting `fill="var(--ink,currentColor)"` still injects root `color="#ff0000"`.
        let attr_sel_var = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3Erect%5Bfill=%22var(--ink,currentColor)%22%5D%7Bopacity:.5%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_asv = recolor_data_uri(attr_sel_var, Rgb::new(255, 0, 0));
        assert!(rec_asv.contains("color%3D%22%23ff0000%22"), "must inject root color when attr selector protects var(--ink,currentColor): {rec_asv}");
        assert!(rec_asv.contains("var(--ink,currentColor)"), "must preserve fill attribute for selector match: {rec_asv}");

        // 3. `opacity="0"` child under `objectBoundingBox` clipPath refuses split so bbox is not shrunk.
        let op0_obb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10"><defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect width="0.5" height="1"/></clipPath></defs><g clip-path="url(#c)" fill="currentColor"><rect width="10" height="10"/><rect x="10" width="10" height="10" opacity="0"/></g><rect x="20" width="10" height="10" fill="red"/></svg>"##;
        assert!(split_mixed_current_color_layers(op0_obb).is_none(), "opacity=0 child under OBB clipPath must decline split");

        // 4. Rendered leaf containing a `<linearGradient>` resource refuses split so resource is not deleted.
        let leaf_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="currentColor"><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="red"/></linearGradient></rect><rect x="10" width="10" height="10" fill="url(#g) blue"/></svg>"##;
        assert!(split_mixed_current_color_layers(leaf_grad).is_none(), "rendered leaf containing inert gradient must decline split");
    }

    #[test]
    fn round33_svg_var_keyframes_use_initial_obb_mask_clip_regressions() {
        // 1. `@keyframes` declaring `--ink` prevents expanding `var(--ink,currentColor)` and injects root color.
        let kf_var = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><style>@keyframes blink { 0% { --ink: red } 100% { --ink: blue } } rect { animation: blink 1s infinite }</style><rect width="24" height="24" fill="var(--ink,currentColor)"/></svg>"##;
        let rec_kf = recolor_adaptive(kf_var, Rgb::new(0, 255, 0));
        assert!(rec_kf.contains(r#"fill="var(--ink,currentColor)""#), "@keyframes --ink must keep var(--ink,currentColor): {rec_kf}");
        assert!(rec_kf.contains(r##"color="#00ff00""##), "must inject root color #00ff00 for fallback: {rec_kf}");

        // 2. `<use>` instances where only one defines `--ink` still recolors the other via root `color`.
        let use_uri = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2248%22%20height=%2224%22%3E%3Cdefs%3E%3Crect%20id=%22r%22%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/defs%3E%3Cuse%20href=%22%23r%22%20style=%22--ink:lime%22/%3E%3Cuse%20href=%22%23r%22%20x=%2224%22/%3E%3C/svg%3E";
        let rec_uu = recolor_data_uri(use_uri, Rgb::new(255, 0, 0));
        assert!(rec_uu.contains("color%3D%22%23ff0000%22"), "must inject root color for un-overridden <use> instance: {rec_uu}");
        assert!(rec_uu.contains("var(--ink,currentColor)"), "must preserve var(--ink,currentColor) for lime <use> instance: {rec_uu}");

        // 3. Unregistered `--ink: initial` is guaranteed-invalid and expands `var(--ink,currentColor)`.
        let init_uri = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--ink:initial;fill:var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_init = recolor_data_uri(init_uri, Rgb::new(255, 0, 0));
        assert!(rec_init.contains("%23ff0000"), "--ink:initial must expand fallback to %23ff0000: {rec_init}");

        // 4. `fill-opacity="0"` leaf under `objectBoundingBox` clipPath declines split so OBB is not shrunk.
        let fo0_obb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40"><defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect width=".5" height="1"/></clipPath></defs><g clip-path="url(#c)" fill="currentColor"><rect width="50" height="40"/><rect x="50" width="50" height="40" fill-opacity="0"/></g><rect x="100" width="20" height="40" fill="red"/></svg>"##;
        assert!(split_mixed_current_color_layers(fo0_obb).is_none(), "fill-opacity=0 leaf under OBB clipPath must decline split");

        // 5. `<mask fill="inherit">` under `<svg>` with `fill:white !important` bakes `fill:white` instead of `fill:inherit`.
        let mask_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" style="fill:black"><style>svg { fill:white !important }</style><mask id="m" fill="inherit"><rect width="80" height="40"/></mask><rect width="80" height="40" fill="currentColor" mask="url(#m)"/><rect x="80" width="20" height="40" fill="red"/></svg>"##;
        let mi_split = split_mixed_current_color_layers(mask_imp).expect("split mask boundary !important");
        assert!(mi_split.leaves[0].1.contains("fill:white"), "mask boundary must bake resolved ancestor fill:white, not inherit: {}", mi_split.leaves[0].1);

        // 6. Inline CSS `style="stroke:currentColor;stroke-width:8"` inside `<g clip-path>` marks clip unsafe and declines split.
        let inline_st_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><clipPath id="c"><path d="M4.5 4h1v8h-1Z M6.5 4h1v8h-1Z M8.5 4h1v8h-1Z M10.5 4h1v8h-1Z"/></clipPath></defs><g clip-path="url(#c)"><rect x="4" y="4" width="8" height="8" fill="red" style="stroke:currentColor;stroke-width:8"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(inline_st_clip).is_none(), "inline stroked mixed-paint child under userSpaceOnUse clipPath must decline split");
    }

    #[test]
    fn round34_svg_var_important_media_unset_obb_mask_regressions() {
        // 1. Stylesheet `--ink: red !important` beats inline normal `--ink: initial`.
        let imp_var = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><style>rect{--ink:red!important}</style><rect width="24" height="24" style="--ink:initial;fill:var(--ink,currentColor)"/></svg>"##;
        let rec_iv = recolor_adaptive(imp_var, Rgb::new(0, 0, 255));
        assert!(rec_iv.contains("var(--ink,currentColor)"), "!important --ink must beat inline --ink:initial: {rec_iv}");
        assert!(!rec_iv.contains("#0000ff"), "must not replace fixed red --ink with #0000ff: {rec_iv}");

        // 2. Inactive `@media print` does not define `--ink` for screen rendering.
        let media_print = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3E@media%20print%7Brect%7B--ink:red%7D%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_mp = recolor_data_uri(media_print, Rgb::new(0, 0, 255));
        assert!(rec_mp.contains("%230000ff"), "@media print --ink must not block fallback recolor: {rec_mp}");

        // 3. Unregistered `--ink: unset` with no ancestor definition expands `var(--ink,currentColor)`.
        let unset_var = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--ink:unset;fill:var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_uv = recolor_data_uri(unset_var, Rgb::new(255, 0, 0));
        assert!(rec_uv.contains("%23ff0000"), "--ink:unset without ancestor def must expand fallback to %23ff0000: {rec_uv}");

        // 4. Hidden leaf under `maskContentUnits="objectBoundingBox"` declines mixed-color split so OBB is preserved.
        let obb_mask_hidden = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40"><defs><mask id="m" maskContentUnits="objectBoundingBox"><rect width=".5" height="1" fill="white"/></mask></defs><g mask="url(#m)"><rect width="40" height="40" fill="currentColor"/><rect x="80" width="20" height="40" visibility="hidden"/></g><rect x="90" width="10" height="40" fill="red"/></svg>"##;
        assert!(split_mixed_current_color_layers(obb_mask_hidden).is_none(), "hidden leaf under OBB mask must decline split");
    }

    #[test]
    fn round35_svg_var_chain_inherit_media_and_obb_line_regressions() {
        // 1. Guaranteed-invalid custom prop chain `--ink: var(--theme)` expands `var(--ink, currentColor)`.
        let invalid_chain = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--ink:var(--theme);fill:var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_ic = recolor_data_uri(invalid_chain, Rgb::new(255, 0, 0));
        assert!(rec_ic.contains("%23ff0000"), "undefined var(--theme) makes --ink invalid and must recolor fallback to %23ff0000: {rec_ic}");

        // 2. Inline `--ink: inherit` beats stylesheet `--ink: initial` and keeps ancestor `--ink: blue`.
        let inherit_beats_init = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" style="--ink:blue"><style>rect{--ink:initial}</style><rect width="24" height="24" style="--ink:inherit;fill:var(--ink,currentColor)"/></svg>"##;
        let rec_ibi = recolor_adaptive(inherit_beats_init, Rgb::new(255, 0, 0));
        assert!(rec_ibi.contains("var(--ink,currentColor)"), "inline --ink:inherit must override stylesheet --ink:initial: {rec_ibi}");
        assert!(!rec_ibi.contains("#ff0000"), "must not recolor inherited blue --ink to #ff0000: {rec_ibi}");

        // 3. Conditional `@media (prefers-color-scheme: dark)` preserves `var(--ink,currentColor)` AND injects root color for light theme.
        let cond_media = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3E@media%20(prefers-color-scheme:dark)%7Brect%7B--ink:white%7D%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_cm = recolor_data_uri(cond_media, Rgb::new(255, 0, 0));
        assert!(rec_cm.contains("var(--ink,currentColor)"), "conditional @media must preserve var(--ink,currentColor) for dark mode: {rec_cm}");
        assert!(rec_cm.contains("%23ff0000"), "conditional @media must inject root color %23ff0000 for light mode fallback: {rec_cm}");

        // 4. Zero-area horizontal `<line>` with OBB currentColor gradient falls back to fixed `red` (not tinted).
        let obb_line_fb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="60"><defs><linearGradient id="g"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><rect width="20" height="20" fill="currentColor"/><rect x="30" width="20" height="20" fill="blue"/><line x1="10" y1="40" x2="90" y2="40" stroke="url(#g) red" stroke-width="12"/></svg>"##;
        let split = split_mixed_current_color_layers(obb_line_fb).expect("split mixed obb line fallback");
        // Adjacent fixed leaves (blue rect + horizontal line with OBB gradient red fallback) merge into one fixed leaf.
        assert_eq!(split.leaves.len(), 2, "blue rect and fixed-fallback line must merge into 1 fixed leaf");
        assert!(split.leaves[0].0, "first leaf must be currentColor");
        assert!(!split.leaves[1].0, "second leaf must be fixed");
        assert!(split.leaves[1].1.contains("<line"), "horizontal line with OBB gradient + red fallback must belong to the fixed leaf: {}", split.leaves[1].1);
    }

    #[test]
    fn round36_svg_inherited_var_cycle_style_media_pct_obb_and_filter_clip_regressions() {
        // 1. Inherited computed custom property `--ink: var(--base)` stays valid when child resets `--base: initial`.
        let inh_var = r##"<svg xmlns="http://www.w3.org/2000/svg" style="--base:red;--ink:var(--base)"><rect width="24" height="24" style="--base:initial" fill="var(--ink,currentColor)"/></svg>"##;
        let rec_iv = recolor_adaptive(inh_var, Rgb::new(0, 0, 255));
        assert!(rec_iv.contains("var(--ink,currentColor)"), "child --base:initial must not invalidate inherited --ink: {rec_iv}");
        assert!(!rec_iv.contains("#0000ff"), "must keep fixed red --ink instead of recoloring to blue: {rec_iv}");

        // 2. Self-referential custom property `--ink: var(--ink, red)` is cyclic (guaranteed-invalid), so outer fallback recolors.
        let self_cycle = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--ink:var(--ink,red);fill:var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_sc = recolor_data_uri(self_cycle, Rgb::new(0, 0, 255));
        assert!(rec_sc.contains("%230000ff"), "cyclic --ink:var(--ink,red) must be invalid and recolor outer fallback to %230000ff: {rec_sc}");

        // 3. `<style media="print">` is inactive on screen and must not suppress `currentColor` fallback.
        let style_print = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%3E%3Cstyle%20media=%22print%22%3Erect%7B--ink:red%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20fill=%22var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_sp = recolor_data_uri(style_print, Rgb::new(0, 0, 255));
        assert!(rec_sp.contains("%230000ff"), "<style media=print> must not define --ink for screen: {rec_sp}");

        // 4. `<rect width="100%" height="100%" fill="url(#g)"/>` with currentColor gradient stays in currentColor leaf.
        let pct_rect_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><defs><linearGradient id="g"><stop stop-color="currentColor"/><stop offset="1" stop-color="currentColor" stop-opacity=".5"/></linearGradient></defs><rect width="100%" height="100%" fill="url(#g)"/><circle cx="6" cy="6" r="3" fill="currentColor"/><circle cx="18" cy="18" r="3" fill="red"/></svg>"##;
        let prg_split = split_mixed_current_color_layers(pct_rect_grad).expect("split pct rect grad");
        assert_eq!(prg_split.leaves.len(), 2);
        assert!(prg_split.leaves[0].0 && prg_split.leaves[0].1.contains("<rect"), "100%x100% rect with currentColor gradient must stay in currentColor leaf: {}", prg_split.leaves[0].1);

        // 5. Filtered child under `<g clip-path>` declines disjoint bbox split so `feOffset` overlap isn't double-clipped.
        let filter_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><defs><clipPath id="c"><rect x="4.5" width="1" height="16"/></clipPath><filter id="move" filterUnits="userSpaceOnUse" x="0" y="0" width="32" height="16"><feOffset dx="-16"/></filter></defs><g clip-path="url(#c)"><rect width="16" height="16" fill="currentColor"/><rect x="16" width="16" height="16" fill="red" filter="url(#move)"/></g></svg>"##;
        assert!(split_mixed_current_color_layers(filter_clip).is_none(), "filtered child inside clipped mixed group must decline split");
    }

    #[test]
    fn round37_svg_var_cycle_rhs_media_and_abs_unit_line_regressions() {
        // 1. Self-referential custom property `--ink: var(--ink, red)` must NOT have its own RHS rewritten to `red`.
        let self_rhs = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" style="--ink:var(--ink,red);fill:var(--ink)"/></svg>"##;
        let rec_sr = recolor_adaptive(self_rhs, Rgb::new(0, 0, 255));
        assert!(rec_sr.contains("--ink:var(--ink,red)"), "must not rewrite cyclic --ink RHS into --ink:red: {rec_sr}");

        // 2. Downstream `--b: var(--a, red)` referencing cyclic `--a: var(--a)` falls back to `red` (valid, not tinted).
        let downstream_fb = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" style="--a:var(--a);--b:var(--a,red)" fill="var(--b,currentColor)"/></svg>"##;
        let rec_df = recolor_adaptive(downstream_fb, Rgb::new(0, 0, 255));
        assert!(rec_df.contains("var(--b,currentColor)"), "valid --b must preserve var(--b,currentColor): {rec_df}");
        assert!(!rec_df.contains("#0000ff"), "valid --b (red) must not be recolored to #0000ff: {rec_df}");

        // 3. `<style media="not all">` is inactive and must not block direct recolor via its `[fill="currentColor"]` selector.
        let not_all_media = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><style media="not all">rect[fill="currentColor"]{color:red}</style><rect width="24" height="24" fill="currentColor"/></svg>"##;
        let rec_nam = recolor_adaptive(not_all_media, Rgb::new(0, 0, 255));
        assert!(rec_nam.contains(r##"fill="#0000ff""##), "inactive <style media=\"not all\"> must not block direct recolor: {rec_nam}");

        // 4. `<line x1="1px" y1="10" x2="1in" y2="90">` is non-degenerate (`1px != 96px`), so OBB currentColor gradient stays in currentColor leaf.
        let abs_unit_line = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="100"><defs><linearGradient id="g"><stop stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><rect width="20" height="20" fill="currentColor"/><rect x="30" width="20" height="20" fill="blue"/><line x1="1px" y1="10" x2="1in" y2="90" stroke="url(#g) red" stroke-width="10"/></svg>"##;
        let aul_split = split_mixed_current_color_layers(abs_unit_line).expect("split abs unit line");
        assert_eq!(aul_split.leaves.len(), 3, "expected [currentColor, fixed, currentColor] leaves");
        assert!(aul_split.leaves[2].0 && aul_split.leaves[2].1.contains("<line"), "1px..1in line must stay in currentColor leaf: {}", aul_split.leaves[2].1);
    }

    #[test]
    fn round38_svg_var_cc_supports_cond_cycle_filter_obb_and_polyline_regressions() {
        // 1. Custom property `--ink: var(--brand, currentColor)` used by `fill: var(--ink)` injects root color.
        let cc_prop = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--ink:var(--brand,currentColor);fill:var(--ink)%22/%3E%3C/svg%3E";
        let rec_cp = recolor_data_uri(cc_prop, Rgb::new(255, 0, 0));
        assert!(rec_cp.contains("%23ff0000"), "custom prop resolving to currentColor must inject root color: {rec_cp}");

        // 2. Conditional `@supports not (display: grid) { rect { --ink: initial } }` must not delete inherited `--ink: red`.
        let supports_init = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" style="--ink:red"><style>@supports not (display: grid){rect{--ink:initial}}</style><rect width="24" height="24" fill="var(--ink,currentColor)"/></svg>"##;
        let rec_si = recolor_adaptive(supports_init, Rgb::new(0, 0, 255));
        assert!(rec_si.contains("var(--ink,currentColor)"), "@supports initial must not erase inherited --ink: {rec_si}");

        // 3. Expanding `opacity: var(--alpha, 1)` in same inline style must not mask conditional `fill: var(--ink, currentColor)`.
        let cond_sibling = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3E@media%20(prefers-color-scheme:dark)%7Brect%7B--ink:white%7D%7D%3C/style%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22fill:var(--ink,currentColor);opacity:var(--alpha,1)%22/%3E%3C/svg%3E";
        let rec_cs = recolor_data_uri(cond_sibling, Rgb::new(255, 0, 0));
        assert!(rec_cs.contains("var(--ink,currentColor)") && rec_cs.contains("%23ff0000"), "expanding sibling var must still inject root color for conditional currentColor fallback: {rec_cs}");

        // 4. Fallback cycle `--base: blue; --ink: var(--base, var(--ink))` makes `--ink` invalid, recoloring outer fallback.
        let fb_cycle = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Crect%20width=%2224%22%20height=%2224%22%20style=%22--base:blue;--ink:var(--base,var(--ink));fill:var(--ink,currentColor)%22/%3E%3C/svg%3E";
        let rec_fc = recolor_data_uri(fb_cycle, Rgb::new(255, 0, 0));
        assert!(rec_fc.contains("%23ff0000"), "cycle inside fallback must invalidate --ink and recolor outer fallback: {rec_fc}");

        // 5. Transparent sibling under OBB `<filter>` declines mixed-color split so filter bbox is preserved.
        let obb_filter = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="20"><defs><filter id="f" filterUnits="objectBoundingBox" x="0" y="0" width="50%" height="100%"><feGaussianBlur stdDeviation="1"/></filter></defs><g filter="url(#f)"><rect width="40" height="20" fill="currentColor"/><rect width="100" height="20" opacity="0"/></g><rect x="80" width="20" height="20" fill="red"/></svg>"##;
        assert!(split_mixed_current_color_layers(obb_filter).is_none(), "transparent sibling under OBB filter must decline split");

        // 6. Horizontal `<polyline>` with OBB currentColor gradient falls back to fixed `red` leaf.
        let horiz_poly = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40"><defs><linearGradient id="g" gradientUnits="objectBoundingBox"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><polyline points="5,10 50,10 95,10" fill="none" stroke="url(#g) red" stroke-width="8"/><rect y="22" width="40" height="16" fill="currentColor"/><rect x="60" y="22" width="40" height="16" fill="blue"/></svg>"##;
        let hp_split = split_mixed_current_color_layers(horiz_poly).expect("split horizontal polyline");
        assert!(!hp_split.leaves[0].0 && hp_split.leaves[0].1.contains("<polyline"), "zero-height polyline with OBB gradient red fallback must go to fixed leaf: {:?}", hp_split.leaves);
    }

    #[test]
    fn round39_svg_use_var_sibling_color_unmatched_rule_pct_line_and_pattern_regressions() {
        // 1. `<use>` target inside `<defs>` with `--ink: var(--brand, currentColor); fill: var(--ink)` injects root color.
        let use_cc_var = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cdefs%3E%3Crect%20id=%22p%22%20width=%2224%22%20height=%2224%22%20style=%22--ink:var(--brand,currentColor);fill:var(--ink)%22/%3E%3C/defs%3E%3Cuse%20href=%22%23p%22/%3E%3C/svg%3E";
        let rec_ucv = recolor_data_uri(use_cc_var, Rgb::new(255, 0, 0));
        assert!(rec_ucv.contains("%23ff0000"), "<use> target custom prop currentColor fallback must inject root color: {rec_ucv}");

        // 2. Unrelated sibling `<circle color="blue" fill="blue"/>` must not block root color injection for `--ink: currentColor; fill: var(--ink)`.
        let sib_color = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24" style="--ink:currentColor;fill:var(--ink)"/><circle cx="12" cy="12" r="4" color="blue" fill="blue"/></svg>"##;
        assert!(supports_color_adaptive(sib_color), "unrelated sibling color=blue must not disable supports_color_adaptive");
        let rec_sc = recolor_adaptive(sib_color, Rgb::new(255, 0, 0));
        assert!(rec_sc.contains(r##"color="#ff0000""##), "must inject root color=#ff0000: {rec_sc}");

        // 3. Unmatched `.badge { --ink: blue }` rule must not suppress `.main { fill: var(--ink, currentColor) }` expansion.
        let unmatched_rule = "data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20width=%2224%22%20height=%2224%22%3E%3Cstyle%3E.badge%7B--ink:blue%7D.main%7Bfill:var(--ink,currentColor)%7D%3C/style%3E%3Crect%20class=%22main%22%20width=%2224%22%20height=%2224%22/%3E%3C/svg%3E";
        let rec_ur = recolor_data_uri(unmatched_rule, Rgb::new(255, 0, 0));
        assert!(rec_ur.contains("%23ff0000"), "unmatched .badge rule must not block .main fallback recolor: {rec_ur}");

        // 4. `<line y1="50%" y2="50">` in `viewBox="0 0 100 100"` has zero height -> OBB gradient falls back to fixed red leaf.
        let pct_eq_line = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100"><defs><linearGradient id="g"><stop stop-color="currentColor"/><stop offset="1" stop-color="currentColor" stop-opacity=".5"/></linearGradient></defs><line x1="0" x2="100" y1="50%" y2="50" stroke-width="40" stroke="url(#g) red"/><rect width="100" height="10" fill="currentColor"/><rect y="90" width="100" height="10" fill="green"/></svg>"##;
        let pel_split = split_mixed_current_color_layers(pct_eq_line).expect("split pct_eq_line");
        assert!(!pel_split.leaves[0].0 && pel_split.leaves[0].1.contains("<line"), "y1=50% y2=50 horizontal line must go to fixed leaf: {:?}", pel_split.leaves);

        // 5. `<pattern>` containing zero-height `<line stroke="url(#g) red">` classifies as Fixed (not PureCurrentColor).
        let pat_fb_line = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100"><defs><linearGradient id="g"><stop stop-color="currentColor"/><stop offset="1" stop-color="currentColor" stop-opacity=".5"/></linearGradient><pattern id="p" patternUnits="userSpaceOnUse" width="100" height="100"><line x1="0" x2="100" y1="50" y2="50" stroke-width="40" stroke="url(#g) red"/></pattern></defs><rect width="100" height="100" fill="url(#p)"/><rect width="100" height="10" fill="currentColor"/><rect y="90" width="100" height="10" fill="green"/></svg>"##;
        let pfl_split = split_mixed_current_color_layers(pat_fb_line).expect("split pat_fb_line");
        assert!(!pfl_split.leaves[0].0 && pfl_split.leaves[0].1.contains("url(#p)"), "pattern with fixed fallback line must go to fixed leaf: {:?}", pfl_split.leaves);
    }
}
