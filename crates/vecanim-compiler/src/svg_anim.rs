//! Native SVG SMIL and CSS `@keyframes` frame sampler.
//!
//! Evaluates `<animate>`, `<animateTransform>`, `<animateMotion>`, `<set>`,
//! and CSS `@keyframes` rules (both `<style>` stylesheets and inline `style`
//! attributes) at discrete timestamps into standalone static SVG documents
//! that render identically across every Native Shell backend without requiring
//! browser SMIL or CSS animation engines.

use crate::math::DetFloat;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use roxmltree::{Document, Node, NodeId};

use vecanim_ir::{AnimationSpec, PlaybackMode, RestAnchor, Rgb, solve_cubic_bezier};
use crate::{
    css::{
        CssAnimName, CssNamespaces, CssSheetItem, CssShorthandToken, is_grouping_at_rule,
        is_unconditional_media_prelude, keyframes_rule_name, parse_animation_name_token,
        parse_css_decls, parse_namespace_rule, parse_stylesheet_items, selector_mentions_attr_ns,
        selector_specificity_if_matches_hover_ns, selector_specificity_if_matches_ns,
        selector_specificity_if_matches_with_styles_ns, split_css_selector_list,
        strip_css_comments_preserve_quotes, strip_important_from_style_text_for,
        tokenize_css_shorthand,
    },
    smil_time::SmilTime,
    svg,
};

const ANIMATION_TAGS: &[&str] = &[
    "animate",
    "animateTransform",
    "animateMotion",
    "animateColor",
    "set",
    "discard",
];

const MAX_SMIL_INSTANCES: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmilBegin {
    time: SmilTime,
    strict_after: Option<SmilTime>,
    is_cyclic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmilIdEntry {
    begin: SmilTime,
    begin_strict_after: Option<SmilTime>,
    end: SmilTime,
    has_pos_dur: bool,
    is_cyclic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmilInterval {
    begin: SmilTime,
    strict_after: Option<SmilTime>,
    end: SmilTime,
    active_dur: SmilTime,
    simple_dur: SmilTime,
    is_cyclic: bool,
}

#[derive(Clone, Debug)]
struct Timing {
    begins: Vec<f64>,
    /// Resolved SMIL active intervals honoring per-instance `end`, `restart`, and exact repetition count.
    smil_intervals: Vec<SmilInterval>,
    dur: f64,
    indefinite: bool,
    repeat_count: f64,
    fill_forwards: bool,
    fill_backwards: bool,
    /// Resolved exact loop period when this SMIL node belongs to a cyclic `begin` graph.
    cycle_period: Option<SmilTime>,
    /// `(begin_time, period)` pairs for starts that repeat periodically.
    /// Empty means all intervals repeat with `cycle_period`.
    periodic_begins: Vec<(SmilTime, SmilTime)>,
    /// True when `restart="whenNotActive"` prevents periodic re-triggers while active.
    restart_when_not_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalcMode {
    Linear,
    Discrete,
    Spline,
    Paced,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MotionRotate {
    None,
    Auto,
    AutoReverse,
    Angle(f32),
}

#[derive(Clone, Debug)]
struct SmilTrack {
    attr: String,
    transform_type: Option<String>,
    motion_path: Option<String>,
    motion_rotate: MotionRotate,
    additive_sum: bool,
    accumulate_sum: bool,
    by_delta: Option<String>,
    values: Vec<String>,
    key_times: Vec<f64>,
    key_points: Vec<f64>,
    key_splines: Vec<[f32; 4]>,
    calc_mode: CalcMode,
    timing: Timing,
}

#[derive(Clone, Debug, Default)]
struct SmilSchedule {
    id_timings: HashMap<String, Vec<SmilIdEntry>>,
    node_cycle_periods: HashMap<NodeId, SmilTime>,
    /// Distinct periods associated with each cyclic `id` attribute, so downstream nodes
    /// triggered by multiple independent cycles (`begin="a.begin;b.begin"`) retain all periods.
    cyclic_id_periods: HashMap<String, Vec<SmilTime>>,
    /// Nodes whose own `begin` list contains a cyclic back-edge (`a` in `begin="0;a.end"`).
    cycle_heads: HashSet<NodeId>,
    /// `id` attributes belonging to nodes in any cycle (so downstream `begin="0.5s;a.begin+1s"`
    /// knows which tokens are periodic vs independent one-shot starts).
    cyclic_ids: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpBoth,
    JumpNone,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CssEasing {
    CubicBezier(f32, f32, f32, f32),
    Steps { count: u32, position: StepPosition },
}

impl Default for CssEasing {
    fn default() -> Self {
        Self::CubicBezier(0.25, 0.1, 0.25, 1.0)
    }
}

impl CssEasing {
    fn evaluate_at(self, x: f64, time: f32, seg_time_map: Option<(f64, f64, bool)>) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::CubicBezier(x1, y1, x2, y2) => solve_cubic_bezier(x as f32, x1, y1, x2, y2),
            Self::Steps { count, position } => {
                let n = i64::from(count.max(1));
                if x >= 1.0 {
                    return 1.0;
                }
                let product = x * (n as f64);
                let nearest = product.round();
                let step_boundary = nearest / (n as f64);
                let prev_step_boundary = ((nearest - 1.0).max(0.0)) / (n as f64);
                let reached_step = match seg_time_map {
                    Some((seg_start, seg_dur, false)) => {
                        nearest >= 1.0
                            && reached_distinct_time_boundary(
                                time,
                                seg_start + prev_step_boundary * seg_dur,
                                seg_start + step_boundary * seg_dur,
                            )
                    }
                    Some((seg_start, seg_dur, true)) => {
                        let target = seg_start + (1.0 - step_boundary) * seg_dur;
                        let prev_t = seg_start + (1.0 - prev_step_boundary) * seg_dur;
                        nearest >= 1.0
                            && target.is_finite()
                            && prev_t.is_finite()
                            && (target as f32) < (prev_t as f32)
                            && time == (target as f32)
                            && (f64::from(time) - target).abs()
                                <= f64::from(f32::EPSILON) * target.abs().max(1.0)
                    }
                    None => (nearest - product) <= 1e-4 && reached_unit_stop(x, step_boundary),
                };
                let snapped = if (nearest - product).abs()
                    <= 4.0 * f64::EPSILON * nearest.abs().max(1.0)
                    || (nearest > product && reached_step)
                {
                    nearest
                } else {
                    product
                };
                let mut current_step = snapped.floor() as i64;
                if matches!(position, StepPosition::JumpStart | StepPosition::JumpBoth) {
                    current_step += 1;
                }
                let jumps = match position {
                    StepPosition::JumpStart | StepPosition::JumpEnd => n,
                    StepPosition::JumpBoth => n + 1,
                    StepPosition::JumpNone => (n - 1).max(1),
                };
                ((current_step.clamp(0, jumps) as f64) / (jumps as f64)) as f32
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CssDirection {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

impl CssDirection {
    fn initial_progress(self) -> f32 {
        match self {
            Self::Normal | Self::Alternate => 0.0,
            Self::Reverse | Self::AlternateReverse => 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CssFillMode {
    forwards: bool,
    backwards: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CssTransformBox {
    /// W3C CSS Transforms default on SVG elements: percentages and `center` resolve against `viewBox`.
    #[default]
    ViewBox,
    /// `transform-box: fill-box` / `content-box`: resolve against the element's fill bounding box.
    FillBox,
    /// `transform-box: stroke-box`: resolve against the element's stroke bounding box.
    StrokeBox,
}

#[derive(Clone, Debug)]
struct CssKeyframe {
    offset: f64,
    props: HashMap<String, String>,
    timing_function: Option<CssEasing>,
}

#[derive(Clone, Debug)]
struct CssAnimBinding {
    name: String,
    dur: f64,
    delay: f64,
    indefinite: bool,
    repeat_count: f64,
    fill_forwards: bool,
    fill_backwards: bool,
    easing: CssEasing,
    direction: CssDirection,
    paused: bool,
}

const ANIM_INH_NAMES: u8 = 1 << 0;
const ANIM_INH_DURATIONS: u8 = 1 << 1;
const ANIM_INH_DELAYS: u8 = 1 << 2;
const ANIM_INH_ITERATIONS: u8 = 1 << 3;
const ANIM_INH_EASINGS: u8 = 1 << 4;
const ANIM_INH_DIRECTIONS: u8 = 1 << 5;
const ANIM_INH_FILL_MODES: u8 = 1 << 6;
const ANIM_INH_PLAY_STATES: u8 = 1 << 7;
const ANIM_INH_ALL: u8 = 0xFF;

#[derive(Clone, Debug)]
enum CssAnimOp {
    /// `vec![]` represents explicit `animation: none`, clearing inherited tracks.
    Shorthand(Vec<(CssAnimName, CssAnimBinding)>),
    InheritMask(u8),
    Names(Vec<CssAnimName>),
    Durations(Vec<f64>),
    Delays(Vec<f64>),
    Iterations(Vec<(bool, f64)>),
    Easings(Vec<CssEasing>),
    Directions(Vec<CssDirection>),
    FillModes(Vec<CssFillMode>),
    PlayStates(Vec<bool>),
    TransformOrigin(String),
    TransformBox(CssTransformBox),
}

#[derive(Clone, Debug, Default)]
struct CssAnimDecl {
    ops: Vec<(CssAnimOp, bool)>,
}

impl CssAnimDecl {
    fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Cascaded CSS animation property state for a single element.
#[derive(Clone, Debug, Default)]
struct CssAnimCascade {
    names: Vec<CssAnimName>,
    durations: Vec<f64>,
    delays: Vec<f64>,
    iterations: Vec<(bool, f64)>,
    easings: Vec<CssEasing>,
    directions: Vec<CssDirection>,
    fill_modes: Vec<CssFillMode>,
    play_states: Vec<bool>,
    inherit_mask: u8,
    transform_origin: Option<String>,
    transform_box: CssTransformBox,
}

impl CssAnimCascade {
    fn apply(&mut self, decl: &CssAnimDecl, only_important: bool) {
        for (op, imp) in &decl.ops {
            if *imp != only_important {
                continue;
            }
            match op {
                CssAnimOp::TransformOrigin(o) => {
                    self.transform_origin = Some(o.clone());
                }
                CssAnimOp::TransformBox(tb) => {
                    self.transform_box = *tb;
                }
                // Shorthand resets all animation longhands per CSS Animations cascade rules.
                CssAnimOp::Shorthand(shorthand) => {
                    self.inherit_mask = 0;
                    self.names = shorthand.iter().map(|(n, _)| n.clone()).collect();
                    self.durations = shorthand.iter().map(|(_, b)| b.dur).collect();
                    self.delays = shorthand.iter().map(|(_, b)| b.delay).collect();
                    self.iterations = shorthand
                        .iter()
                        .map(|(_, b)| (b.indefinite, b.repeat_count))
                        .collect();
                    self.easings = shorthand.iter().map(|(_, b)| b.easing).collect();
                    self.directions = shorthand.iter().map(|(_, b)| b.direction).collect();
                    self.fill_modes = shorthand
                        .iter()
                        .map(|(_, b)| CssFillMode {
                            forwards: b.fill_forwards,
                            backwards: b.fill_backwards,
                        })
                        .collect();
                    self.play_states = shorthand.iter().map(|(_, b)| b.paused).collect();
                }
                CssAnimOp::InheritMask(mask) => {
                    self.inherit_mask |= *mask;
                }
                CssAnimOp::Names(names) => {
                    self.names = names.clone();
                    self.inherit_mask &= !ANIM_INH_NAMES;
                }
                CssAnimOp::Durations(durs) => {
                    self.durations = durs.clone();
                    self.inherit_mask &= !ANIM_INH_DURATIONS;
                }
                CssAnimOp::Delays(delays) => {
                    self.delays = delays.clone();
                    self.inherit_mask &= !ANIM_INH_DELAYS;
                }
                CssAnimOp::Iterations(iters) => {
                    self.iterations = iters.clone();
                    self.inherit_mask &= !ANIM_INH_ITERATIONS;
                }
                CssAnimOp::Easings(easings) => {
                    self.easings = easings.clone();
                    self.inherit_mask &= !ANIM_INH_EASINGS;
                }
                CssAnimOp::Directions(dirs) => {
                    self.directions = dirs.clone();
                    self.inherit_mask &= !ANIM_INH_DIRECTIONS;
                }
                CssAnimOp::FillModes(fills) => {
                    self.fill_modes = fills.clone();
                    self.inherit_mask &= !ANIM_INH_FILL_MODES;
                }
                CssAnimOp::PlayStates(states) => {
                    self.play_states = states.clone();
                    self.inherit_mask &= !ANIM_INH_PLAY_STATES;
                }
            }
        }
    }

    fn materialize(self) -> (Vec<CssAnimBinding>, Option<String>, CssTransformBox) {
        let mut out = Vec::with_capacity(self.names.len());
        for (idx, anim_name) in self.names.into_iter().enumerate() {
            let CssAnimName::Named(name) = anim_name else {
                continue;
            };
            let dur = if self.durations.is_empty() {
                0.0
            } else {
                self.durations[idx % self.durations.len()].max(0.0)
            };
            let delay = if self.delays.is_empty() {
                0.0
            } else {
                self.delays[idx % self.delays.len()]
            };
            let (indefinite, repeat_count) = if self.iterations.is_empty() {
                (false, 1.0)
            } else {
                self.iterations[idx % self.iterations.len()]
            };
            let easing = if self.easings.is_empty() {
                CssEasing::default()
            } else {
                self.easings[idx % self.easings.len()]
            };
            let direction = if self.directions.is_empty() {
                CssDirection::Normal
            } else {
                self.directions[idx % self.directions.len()]
            };
            let fill = if self.fill_modes.is_empty() {
                CssFillMode::default()
            } else {
                self.fill_modes[idx % self.fill_modes.len()]
            };
            let paused = if self.play_states.is_empty() {
                false
            } else {
                self.play_states[idx % self.play_states.len()]
            };
            out.push(CssAnimBinding {
                name,
                dur,
                delay,
                indefinite,
                repeat_count,
                fill_forwards: fill.forwards,
                fill_backwards: fill.backwards,
                easing,
                direction,
                paused,
            });
        }
        (out, self.transform_origin, self.transform_box)
    }
}

#[derive(Clone, Debug, Default)]
struct CssStyleInfo {
    keyframes: HashMap<String, Vec<CssKeyframe>>,
    rules: Vec<CssRule>,
    static_rules: Vec<CssStaticRule>,
    static_css_props: std::collections::HashSet<String>,
    has_style_attr_selector: bool,
}

#[derive(Clone, Debug)]
struct CssStaticRule {
    selectors: Vec<String>,
    namespaces: Option<CssNamespaces>,
    decls: Vec<(String, String, bool)>,
}

#[derive(Clone, Debug)]
struct CssRule {
    selectors: Vec<String>,
    namespaces: Option<CssNamespaces>,
    decl: CssAnimDecl,
}

#[derive(Clone, Copy, Debug)]
struct InspectionDetails {
    spec: AnimationSpec,
    /// Offset in seconds into steady-state playback for looping CSS animations with positive startup delays.
    loop_steady_offset: f32,
}

/// Inspects an SVG document for SMIL or CSS animations and returns its playback specification.
///
/// Returns `None` when the document has no animatable tracks.
pub fn inspect_svg_animation(raw_svg: &str) -> Option<AnimationSpec> {
    let resolved = svg::resolve_css_var_fallbacks(raw_svg);
    let doc = Document::parse_with_options(
        resolved.as_ref(),
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ).ok()?;
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    inspect_parsed(&doc, &css, &schedule).map(|d| d.spec)
}

fn inspect_parsed(
    doc: &Document<'_>,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
) -> Option<InspectionDetails> {
    let mut any = false;
    let mut has_loop = false;
    let mut loop_periods: Vec<f32> = Vec::new();
    let mut max_loop_delay = 0.0_f32;
    let mut max_finite_end = 0.0_f32;
    let mut has_finite_intro = false;

    let smil_targets = collect_smil_targets(doc);
    let bound_smil_ids: HashSet<NodeId> = smil_targets
        .values()
        .flat_map(|v| v.iter().map(|(_, n)| n.id()))
        .collect();

    for node in doc.descendants().filter(|n| n.is_element()) {
        if bound_smil_ids.contains(&node.id()) && node.tag_name().name() == "discard" {
            if let Some(t) = parse_discard_begin_time(node, schedule)
                && !is_node_or_ancestor_discarded_at_smil(node, t, &smil_targets, schedule, 0)
            {
                any = true;
                has_finite_intro = true;
                max_finite_end = max_finite_end.max(t.as_secs_f32().max(0.05));
            }
            continue;
        }
        if bound_smil_ids.contains(&node.id())
            && let Some(track) = parse_smil_track(node, schedule)
        {
            if let Some(ref path_d) = track.motion_path
                && !path_d.is_empty()
                && sample_motion_path(path_d, 0.0).is_none()
            {
                continue;
            }
            any = true;
            if let Some(period) = track.timing.cycle_period {
                has_loop = true;
                loop_periods.push(period.as_secs_f32());
                let mut cyclic_max_begin = 0.0_f32;
                for iv in &track.timing.smil_intervals {
                    let iv_is_periodic = iv.is_cyclic
                        || track
                            .timing
                            .periodic_begins
                            .iter()
                            .any(|&(pb, _)| pb == iv.begin);
                    if iv_is_periodic {
                        cyclic_max_begin = cyclic_max_begin.max(iv.begin.as_secs_f32());
                    } else {
                        let t_end = if iv.end.is_finite() {
                            SmilTime::distinct_finite_end_f32(iv.begin, iv.active_dur, iv.end)
                        } else {
                            SmilTime::distinct_finite_end_f32(
                                iv.begin,
                                SmilTime::ONE_MS,
                                iv.begin.non_negative().add(SmilTime::ONE_MS),
                            )
                        };
                        if t_end > 0.0 {
                            has_finite_intro = true;
                        }
                        max_finite_end = max_finite_end.max(t_end);
                    }
                }
                if cyclic_max_begin > 0.0 {
                    max_loop_delay = max_loop_delay.max(cyclic_max_begin);
                }
            } else if node.tag_name().name() == "set" {
                for iv in &track.timing.smil_intervals {
                    let t_end = if iv.end.is_finite() {
                        SmilTime::distinct_finite_end_f32(iv.begin, iv.active_dur, iv.end)
                    } else {
                        SmilTime::distinct_finite_end_f32(
                            iv.begin,
                            SmilTime::ONE_MS,
                            iv.begin.non_negative().add(SmilTime::ONE_MS),
                        )
                    };
                    if t_end > 0.0 {
                        has_finite_intro = true;
                    }
                    max_finite_end = max_finite_end.max(t_end);
                }
            } else if track.timing.indefinite {
                has_loop = true;
                let mut period = track.timing.dur;
                // An infinitely repeating `accumulate="sum"` rotation (e.g. `0 -> 90` deg in 1s)
                // completes a full visual 360-deg cycle every `k` iterations rather than 1.
                if track.accumulate_sum
                    && track
                        .transform_type
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("rotate"))
                    && let Some(last_v) = track.values.last()
                    && let Some(deg) = parse_number_list(last_v).first().copied()
                {
                    let delta = (f64::from(deg).rem_euclid(360.0)).abs();
                    if delta > 1e-4 && (360.0 - delta).abs() > 1e-4 {
                        for k in 2..=360u32 {
                            if period * f64::from(k) > 60.0 + 1e-6 {
                                break;
                            }
                            let rem = (delta * f64::from(k)).rem_euclid(360.0);
                            if rem < 1e-3 || (360.0 - rem) < 1e-3 {
                                period *= f64::from(k);
                                break;
                            }
                        }
                    }
                } else if track.accumulate_sum
                    && track.attr.eq_ignore_ascii_case("stroke-dashoffset")
                    && let Some(last_v) = track.values.last()
                    && let Some(step_raw) = parse_number_list(last_v).first().copied()
                {
                    let target_node = node
                        .attribute("href")
                        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                        .and_then(|h| h.trim().strip_prefix('#'))
                        .and_then(|id| {
                            doc.descendants()
                                .find(|n| n.is_element() && n.attribute("id") == Some(id))
                        })
                        .or_else(|| node.parent_element());
                    if let Some(t_elem) = target_node
                        && let Some(da_raw) =
                            resolve_static_prop_value(t_elem, "stroke-dasharray", css)
                    {
                        let nums = parse_number_list(&da_raw);
                        if !nums.is_empty() && nums.iter().all(|&v| v.is_finite() && v >= 0.0) {
                            let mut dash_period: f64 = nums.iter().map(|&v| f64::from(v)).sum();
                            if nums.len() % 2 == 1 {
                                dash_period *= 2.0;
                            }
                            let delta = f64::from(step_raw.abs()).rem_euclid(dash_period);
                            if dash_period > 1e-4
                                && delta > 1e-4
                                && (dash_period - delta).abs() > 1e-4
                            {
                                for k in 2..=360u32 {
                                    if period * f64::from(k) > 60.0 + 1e-6 {
                                        break;
                                    }
                                    let rem = (delta * f64::from(k)).rem_euclid(dash_period);
                                    if rem < 1e-3 || (dash_period - rem) < 1e-3 {
                                        period *= f64::from(k);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                } else if track.accumulate_sum
                    && track.attr.eq_ignore_ascii_case("patternTransform")
                    && track
                        .transform_type
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("translate"))
                    && let Some(last_v) = track.values.last()
                {
                    let nums = parse_number_list(last_v);
                    let dx = nums.first().copied().map(f64::from).unwrap_or(0.0);
                    let dy = nums.get(1).copied().map(f64::from).unwrap_or(0.0);
                    let target_node = node
                        .attribute("href")
                        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                        .and_then(|h| h.trim().strip_prefix('#'))
                        .and_then(|id| {
                            doc.descendants()
                                .find(|n| n.is_element() && n.attribute("id") == Some(id))
                        })
                        .or_else(|| node.parent_element());
                    if let Some(p_elem) = target_node
                        && p_elem.tag_name().name() == "pattern"
                        && p_elem
                            .attribute("patternUnits")
                            .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"))
                    {
                        let pw = p_elem
                            .attribute("width")
                            .and_then(parse_f32_prefix)
                            .map(f64::from)
                            .unwrap_or(0.0);
                        let ph = p_elem
                            .attribute("height")
                            .and_then(parse_f32_prefix)
                            .map(f64::from)
                            .unwrap_or(0.0);
                        let x_ok = |k: u32| {
                            if dx.abs() <= 1e-4 {
                                return true;
                            }
                            if pw <= 1e-4 {
                                return false;
                            }
                            let rem = (dx.abs() * f64::from(k)).rem_euclid(pw);
                            rem < 1e-3 || (pw - rem) < 1e-3
                        };
                        let y_ok = |k: u32| {
                            if dy.abs() <= 1e-4 {
                                return true;
                            }
                            if ph <= 1e-4 {
                                return false;
                            }
                            let rem = (dy.abs() * f64::from(k)).rem_euclid(ph);
                            rem < 1e-3 || (ph - rem) < 1e-3
                        };
                        if !x_ok(1) || !y_ok(1) {
                            for k in 2..=360u32 {
                                if period * f64::from(k) > 60.0 + 1e-6 {
                                    break;
                                }
                                if x_ok(k) && y_ok(k) {
                                    period *= f64::from(k);
                                    break;
                                }
                            }
                        }
                    }
                }
                loop_periods.push(period as f32);
                let latest_inf_begin = track
                    .timing
                    .smil_intervals
                    .iter()
                    .filter(|iv| iv.end.is_indefinite())
                    .map(|iv| iv.begin.as_secs_f32())
                    .reduce(f32::max)
                    .unwrap_or(0.0);
                if latest_inf_begin > 0.0 {
                    max_loop_delay = max_loop_delay.max(latest_inf_begin);
                }
            } else {
                for iv in &track.timing.smil_intervals {
                    if iv.end.is_finite() {
                        let t_end = SmilTime::distinct_finite_end_f32(
                            iv.begin,
                            iv.active_dur,
                            iv.end,
                        );
                        if t_end > 0.0 {
                            has_finite_intro = true;
                        }
                        max_finite_end = max_finite_end.max(t_end);
                    }
                }
            }
        }

        if !css.keyframes.is_empty() {
            let (anims, _, _) = resolve_element_css(node, css);
            for anim in anims {
                if css
                    .keyframes
                    .get(&anim.name)
                    .is_some_and(|frames| !frames.is_empty())
                {
                    any = true;
                    if anim.paused {
                        continue;
                    }
                    if anim.dur <= 0.0 {
                        let d = SmilTime::from_secs_f64(anim.delay).unwrap_or(SmilTime::ZERO);
                        max_finite_end =
                            max_finite_end.max(SmilTime::distinct_finite_end_f32(d, SmilTime::ZERO, d));
                    } else if anim.indefinite {
                        has_loop = true;
                        let cycle_dur = match anim.direction {
                            CssDirection::Alternate | CssDirection::AlternateReverse => {
                                (anim.dur * 2.0) as f32
                            }
                            CssDirection::Normal | CssDirection::Reverse => anim.dur as f32,
                        };
                        loop_periods.push(cycle_dur);
                        if anim.delay > 0.0 {
                            max_loop_delay = max_loop_delay.max(anim.delay as f32);
                        }
                    } else {
                        let active_dur = anim.dur * anim.repeat_count;
                        let b = SmilTime::from_secs_f64(anim.delay).unwrap_or(SmilTime::ZERO);
                        let ad = SmilTime::from_secs_f64(active_dur).unwrap_or(SmilTime::Indefinite);
                        let end = SmilTime::distinct_finite_end_f32(b, ad, b.add(ad));
                        if end > 0.0 {
                            has_finite_intro = true;
                        }
                        max_finite_end = max_finite_end.max(end);
                    }
                }
            }
        }
    }

    if !any {
        return None;
    }

    if has_loop {
        let combined = combine_loop_periods(&loop_periods);
        let loop_secs = combined.clamp(0.05, 60.0);
        let loop_frames = if loop_secs <= 1.2 {
            36
        } else if loop_secs <= 3.0 {
            48
        } else {
            60
        };
        if max_finite_end > 0.05 || has_finite_intro {
            let intro_secs = max_finite_end.max(max_loop_delay).clamp(0.05, 60.0);
            let intro_frames = ((intro_secs * 24.0).round() as usize).clamp(6, 36);
            Some(InspectionDetails {
                spec: AnimationSpec::new(
                    PlaybackMode::IntroLoop {
                        intro_ms: intro_secs * 1000.0,
                        loop_ms: loop_secs * 1000.0,
                        intro_frames,
                    },
                    intro_frames + loop_frames,
                ),
                loop_steady_offset: max_loop_delay.max(max_finite_end),
            })
        } else {
            Some(InspectionDetails {
                spec: AnimationSpec::new(
                    PlaybackMode::Loop {
                        duration_ms: loop_secs * 1000.0,
                    },
                    loop_frames,
                ),
                loop_steady_offset: max_loop_delay,
            })
        }
    } else {
        let dur_secs = max_finite_end.clamp(0.2, 60.0);
        let frames = if dur_secs <= 1.2 {
            36
        } else if dur_secs <= 3.0 {
            48
        } else {
            60
        };
        Some(InspectionDetails {
            spec: AnimationSpec::new(
                PlaybackMode::OneShot {
                    duration_ms: dur_secs * 1000.0,
                    reset_on_end: false,
                },
                frames,
            ),
            loop_steady_offset: 0.0,
        })
    }
}

/// Samples `frame_count` standalone static SVG documents evenly across the icon's animation cycle.
///
/// When animated strokes or transforms extend beyond the authored `viewBox` (for example a `scale(1.2)`
/// hover pulse), every sampled frame's `viewBox` is expanded uniformly so standalone SVG renderers do
/// not clip the motion. Use [`sample_svg_frames_with_bleed`] to also receive the normalized bleed ratio
/// for zero-jump layout alignment in UI containers.
pub fn sample_svg_frames(raw_svg: &str, frame_count: usize, color: Option<Rgb>) -> Vec<String> {
    sample_svg_frames_with_bleed(raw_svg, frame_count, color).0
}

/// Samples `frame_count` standalone static SVG documents together with the uniform normalized
/// bleed ratio (`0.0` when all frames remain inside the authored `viewBox`, up to `0.55`).
///
/// When `bleed > 0.0`, every returned SVG has its `viewBox` expanded symmetrically by
/// `bleed * width` on left/right and `bleed * height` on top/bottom so rendering it in a box
/// inset by `-bleed` with size `1.0 + 2.0 * bleed` preserves exact 1:1 resting pixel alignment
/// while letting overflowing animations render unclipped.
pub fn sample_svg_frames_with_bleed(
    raw_svg: &str,
    frame_count: usize,
    color: Option<Rgb>,
) -> (Vec<String>, f32) {
    let recolored;
    let resolved;
    let source = match color {
        Some(rgb) => {
            recolored = svg::recolor_adaptive(raw_svg, rgb);
            recolored.as_str()
        }
        None => {
            resolved = svg::resolve_css_var_fallbacks(raw_svg);
            resolved.as_ref()
        }
    };

    if frame_count == 0 {
        return (Vec::new(), 0.0);
    }
    let count = frame_count;
    let Ok(doc) = Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return (vec![source.to_owned(); count], 0.0);
    };
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    let Some(details) = inspect_parsed(&doc, &css, &schedule) else {
        return (vec![source.to_owned(); count], 0.0);
    };

    let root = doc.root_element();
    let view_box = parse_view_box(root);
    let bleed_view_box = reliable_view_box(root);

    let mut frames: Vec<String> = if count == 1 {
        let t0 = if matches!(details.spec.mode, PlaybackMode::Loop { .. }) {
            details.loop_steady_offset
        } else {
            0.0
        };
        vec![render_node_at(root, t0, &css, &schedule, view_box)]
    } else {
        match details.spec.mode {
            PlaybackMode::IntroLoop {
                intro_ms,
                loop_ms,
                intro_frames,
            } => {
                let intro_secs = (intro_ms / 1000.0).max(0.05);
                let loop_secs = (loop_ms / 1000.0).max(0.05);
                let eff_intro = if count == details.spec.frame_count {
                    intro_frames.min(count - 1).max(1)
                } else {
                    ((intro_frames as f32 / details.spec.frame_count.max(1) as f32) * count as f32)
                        .round()
                        .clamp(1.0, (count - 1) as f32) as usize
                };
                let eff_loop = (count - eff_intro).max(1);
                let offset = details.loop_steady_offset;
                (0..count)
                    .map(|i| {
                        let time = if i < eff_intro {
                            (i as f32 / eff_intro as f32) * intro_secs
                        } else {
                            offset + ((i - eff_intro) as f32 / eff_loop as f32) * loop_secs
                        };
                        render_node_at(root, time, &css, &schedule, view_box)
                    })
                    .collect()
            }
            _ => {
                let duration_secs = (details.spec.duration_ms() / 1000.0).max(0.05);
                let loops = details.spec.loops();
                let offset = if loops { details.loop_steady_offset } else { 0.0 };
                (0..count)
                    .map(|i| {
                        let progress = if loops {
                            i as f32 / count as f32
                        } else {
                            i as f32 / (count - 1) as f32
                        };
                        let time = offset + progress * duration_secs;
                        render_node_at(root, time, &css, &schedule, view_box)
                    })
                    .collect()
            }
        }
    };

    let bleed = match bleed_view_box {
        Some(vb) => {
            // R36-04 / R37-05 / R38-04: Measure viewBox origin and size changes against the
            // viewport's own width/height (not the origin's absolute magnitude) so both tiny
            // viewBoxes (`0.0001 -> 0.00005`) and distant-origin pans (`1000000 -> 1000008` on
            // width `10`) are accurately detected as dynamic.
            let root_vb_static = frames.iter().all(|f| {
                Document::parse(f)
                    .ok()
                    .and_then(|d| reliable_view_box(d.root_element()))
                    .is_some_and(|fvb| {
                        let tol_x = 1e-4 * vb[2].abs();
                        let tol_y = 1e-4 * vb[3].abs();
                        let tol_w = 1e-4 * vb[2].abs();
                        let tol_h = 1e-4 * vb[3].abs();
                        (fvb[0] - vb[0]).abs() <= tol_x
                            && (fvb[1] - vb[1]).abs() <= tol_y
                            && (fvb[2] - vb[2]).abs() <= tol_w
                            && (fvb[3] - vb[3]).abs() <= tol_h
                    })
            });
            if root_vb_static {
                let b = compute_frames_bleed(&frames, vb);
                if b > 0.0 {
                    // R37-04: Only commit positive `bleed` when EVERY frame expands cleanly.
                    let expanded: Option<Vec<String>> = frames
                        .iter()
                        .map(|frame| expand_svg_view_box(frame, vb, b))
                        .collect();
                    if let Some(next_frames) = expanded {
                        frames = next_frames;
                        b
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        None => 0.0,
    };
    (frames, bleed)
}

/// Evaluates `raw_svg` at a single timestamp `time_secs` into a standalone static SVG document.
pub fn sample_svg_at(raw_svg: &str, time_secs: f32, color: Option<Rgb>) -> String {
    let recolored;
    let resolved;
    let source = match color {
        Some(rgb) => {
            recolored = svg::recolor_adaptive(raw_svg, rgb);
            recolored.as_str()
        }
        None => {
            resolved = svg::resolve_css_var_fallbacks(raw_svg);
            resolved.as_ref()
        }
    };
    let Ok(doc) = Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return source.to_owned();
    };
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    let root = doc.root_element();
    let view_box = parse_view_box(root);
    render_node_at(root, time_secs, &css, &schedule, view_box)
}

// `RestAnchor` is defined in `vecanim_ir`.

fn needs_mid_cycle_static_pose(
    doc: &Document<'_>,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
) -> bool {
    if !css.keyframes.is_empty() {
        return true;
    }
    let smil_targets = collect_smil_targets(doc);
    smil_targets
        .iter()
        .flat_map(|(&target_id, tracks)| {
            let target_node = doc.get_node(target_id);
            tracks.iter().map(move |&(_, n)| (target_node, n))
        })
        .any(|(target_node, n)| {
            parse_smil_track(n, schedule).is_some_and(|t| {
                if !(t.timing.indefinite || t.timing.cycle_period.is_some()) {
                    return false;
                }
                match t.attr.as_str() {
                    "r" | "rx" | "ry" | "cx" | "cy" | "x" | "y" | "width" | "height" => true,
                    "stroke-dasharray" | "stroke-dashoffset" => {
                        let parent = target_node.or_else(|| n.parent_element());
                        let has_inherited_dash = parent.is_some_and(|p| {
                            p.ancestors().any(|a| {
                                a.is_element()
                                    && (a.attribute("stroke-dasharray").is_some()
                                        || resolve_local_static_prop_value(
                                            a,
                                            "stroke-dasharray",
                                            css,
                                            false,
                                        )
                                        .is_some_and(|v| {
                                            !v.trim().eq_ignore_ascii_case("none")
                                                && !v.trim().eq_ignore_ascii_case("initial")
                                        }))
                            })
                        });
                        let has_solid_none = parent.is_some_and(|p| {
                            smil_targets
                                .get(&p.id())
                                .into_iter()
                                .flatten()
                                .any(|&(_, c)| {
                                    parse_smil_track(c, schedule).is_some_and(|st| {
                                        st.attr == "stroke-dasharray"
                                            && st
                                                .values
                                                .iter()
                                                .any(|v| v.trim().eq_ignore_ascii_case("none"))
                                    })
                                })
                        });
                        !has_solid_none && (has_inherited_dash || t.attr == "stroke-dasharray")
                    }
                    "transform" => {
                        t.transform_type.as_deref() == Some("scale")
                            && t.values
                                .first()
                                .and_then(|v| parse_f32_prefix(v))
                                .is_some_and(|s| s.abs() <= 0.05)
                    }
                    _ => false,
                }
            })
        })
}

#[allow(dead_code)]
fn is_draw_in_oneshot(doc: &Document<'_>, css: &CssStyleInfo, schedule: &SmilSchedule) -> bool {
    let smil_targets = collect_smil_targets(doc);
    let smil_draw_in = smil_targets.values().flatten().any(|&(_, n)| {
        parse_smil_track(n, schedule).is_some_and(|t| {
            if t.timing.indefinite || t.timing.cycle_period.is_some() || t.values.len() < 2 {
                return false;
            }
            let first = t.values.first().and_then(|v| parse_f32_prefix(v));
            let last = t.values.last().and_then(|v| parse_f32_prefix(v));
            match (t.attr.as_str(), first, last) {
                ("stroke-dashoffset", Some(a), Some(b)) => a.abs() > 0.5 && b.abs() <= 0.5,
                ("opacity" | "fill-opacity" | "stroke-opacity", Some(a), Some(b)) => {
                    a <= 0.05 && b >= 0.9
                }
                _ => false,
            }
        })
    });
    if smil_draw_in {
        return true;
    }
    if css.keyframes.is_empty() {
        return false;
    }
    doc.descendants().filter(|n| n.is_element()).any(|el| {
        let (anims, _, _) = resolve_element_css(el, css);
        anims.into_iter().any(|anim| {
            if anim.indefinite {
                return false;
            }
            let Some(frames) = css.keyframes.get(&anim.name) else {
                return false;
            };
            let Some(first) = frames.first() else {
                return false;
            };
            let Some(last) = frames.last() else {
                return false;
            };
            if first.offset > 0.05 || last.offset < 0.95 {
                return false;
            }
            let opacity_draw_in = first
                .props
                .get("opacity")
                .and_then(|v| parse_f32_prefix(v))
                .is_some_and(|a| a <= 0.05)
                && last
                    .props
                    .get("opacity")
                    .and_then(|v| parse_f32_prefix(v))
                    .is_some_and(|b| b >= 0.9);
            let dash_draw_in = first
                .props
                .get("stroke-dashoffset")
                .and_then(|v| parse_f32_prefix(v))
                .is_some_and(|a| a.abs() > 0.5)
                && last
                    .props
                    .get("stroke-dashoffset")
                    .and_then(|v| parse_f32_prefix(v))
                    .is_some_and(|b| b.abs() <= 0.5);
            opacity_draw_in || dash_draw_in
        })
    })
}

#[allow(dead_code)]
fn matrices_close(a: [f32; 6], b: [f32; 6]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-3)
}

#[allow(dead_code)]
fn attr_values_equal(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a == b {
        return true;
    }
    if let (Ok(na), Ok(nb)) = (a.parse::<f32>(), b.parse::<f32>())
        && na.is_finite()
        && nb.is_finite()
    {
        return (na - nb).abs() <= 1e-4;
    }
    false
}

#[allow(dead_code)]
fn has_displaced_freeze_end(
    doc: &Document<'_>,
    static_doc: Option<&Document<'_>>,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
) -> bool {
    let view_box = parse_view_box(doc.root_element());
    // Index non-animation/non-style elements of `static_doc` in document order so we can
    // compare each element's frozen end pose against its actual rendered `static_svg` pose.
    let is_structural = |n: Node<'_, '_>| {
        let name = n.tag_name().name();
        n.is_element() && !ANIMATION_TAGS.contains(&name) && name != "style"
    };
    let static_elements: Vec<Node<'_, '_>> = static_doc
        .map(|sdoc| sdoc.descendants().filter(|&n| is_structural(n)).collect())
        .unwrap_or_default();

    let smil_targets = collect_smil_targets(doc);
    let mut elem_index = 0_usize;
    for node in doc.descendants().filter(|&n| is_structural(n)) {
        let static_node = static_elements.get(elem_index).copied();
        elem_index += 1;

        let Some(tracks) = smil_targets.get(&node.id()) else {
            continue;
        };
        for &(_, child) in tracks {
            let Some(t) = parse_smil_track(child, schedule) else {
                continue;
            };
            if t.timing.indefinite || t.timing.cycle_period.is_some() || !t.timing.fill_forwards {
                continue;
            }
            let Some(last_iv) = t.timing.smil_intervals.last() else {
                continue;
            };
            if !last_iv.end.is_finite() {
                continue;
            }
            let end_time = last_iv.end.as_secs_f32();
            if let Some(ref path_d) = t.motion_path {
                let Some((_, _, prog)) = t.timing.eval_smil(end_time + 1e-3) else {
                    continue;
                };
                let eff_prog = eval_motion_progress(&t, prog);
                let sampled = if t.calc_mode == CalcMode::Discrete {
                    sample_motion_path_discrete(path_d, eff_prog)
                } else {
                    sample_motion_path_with_tangent(path_d, eff_prog)
                };
                let Some((x, y, tangent_deg)) = sampled else {
                    continue;
                };
                let base_tf = node.attribute("transform").unwrap_or("").trim();
                let base_mat = parse_svg_transform_matrix(base_tf);
                let static_tf = static_node
                    .and_then(|s| s.attribute("transform"))
                    .unwrap_or(base_tf)
                    .trim();
                let static_mat = parse_svg_transform_matrix(static_tf);
                let motion_tf = format_motion_transform(x, y, tangent_deg, t.motion_rotate);
                let final_mat = mat_mul(base_mat, parse_svg_transform_matrix(&motion_tf));
                if !matrices_close(final_mat, static_mat) {
                    return true;
                }
                continue;
            }
            let base_val = if let Some(kind) = &t.transform_type {
                if kind.eq_ignore_ascii_case("scale") {
                    "1".to_owned()
                } else {
                    "0".to_owned()
                }
            } else {
                smil_base_attr_value(node, t.attr.as_str(), css)
            };
            let vb = parse_view_box(node.document().root_element());
            let Some((_, _, frozen_val)) =
                evaluate_smil_track_timed(&t, end_time + 1e-3, Some(base_val.as_str()), vb)
            else {
                continue;
            };
            let last = frozen_val.trim();
            let first = if t.values.len() >= 2 && !t.values[0].trim().is_empty() {
                t.values[0].trim()
            } else {
                base_val.trim()
            };
            if attr_values_equal(first, last) {
                continue;
            }

            if t.attr == "transform" {
                let kind = t.transform_type.as_deref().unwrap_or("translate");
                let base_tf = node.attribute("transform").unwrap_or("").trim();
                let base_mat = parse_svg_transform_matrix(base_tf);
                let static_tf = static_node
                    .and_then(|s| s.attribute("transform"))
                    .unwrap_or(base_tf)
                    .trim();
                let static_mat = parse_svg_transform_matrix(static_tf);
                let formatted_last = format_smil_transform(kind, last);
                let track_end_mat = parse_svg_transform_matrix(&formatted_last);
                let final_mat = if t.additive_sum {
                    mat_mul(base_mat, track_end_mat)
                } else {
                    track_end_mat
                };
                if matrices_close(final_mat, static_mat) {
                    continue;
                }
                return true;
            }

            // Non-transform attributes (e.g. `d`, `stroke-dashoffset`, `opacity`):
            // when `static_svg` is available, check directly whether the static pose kept
            // the start value (displaced end) or already froze the end value (matches end).
            if let Some(snode) = static_node {
                let raw_static = snode.attribute(t.attr.as_str()).map(str::trim).unwrap_or("");
                let default_static = match t.attr.as_str() {
                    "x" | "y" | "cx" | "cy" | "rx" | "ry" | "r" | "x1" | "y1" | "x2" | "y2"
                    | "dx" | "dy" | "stroke-dashoffset" => "0",
                    "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity"
                    | "stroke-width" => "1",
                    _ => "",
                };
                let static_val = if raw_static.is_empty() {
                    default_static
                } else {
                    raw_static
                };
                if attr_values_equal(static_val, last) {
                    continue;
                }
                if !static_val.is_empty() && attr_values_equal(static_val, first) {
                    return true;
                }
            }
        }
    }

    if css.keyframes.is_empty() {
        return false;
    }
    let mut css_elem_index = 0_usize;
    for n in doc.descendants().filter(|&n| is_structural(n)) {
        let static_node = static_elements.get(css_elem_index).copied();
        css_elem_index += 1;
        let (anims, origin, transform_box) = resolve_element_css(n, css);
        for anim in anims {
            if anim.indefinite || !anim.fill_forwards {
                continue;
            }
            let Some(frames) = css.keyframes.get(&anim.name) else {
                continue;
            };
            if frames.is_empty() {
                continue;
            }
            // Share the exact frame-sampler evaluation (including implicit 0%/100% neutral
            // stops, `direction`, and `repeat_count`) to inspect the true frozen end pose.
            let node_vb = node_enclosing_view_box(n, view_box);
            let empty_overrides = HashMap::new();
            let end_time = ((anim.delay + anim.dur * anim.repeat_count).max(0.0) + 0.01) as f32;
            let evaluated = evaluate_css_animation(
                &anim,
                frames,
                end_time,
                n,
                css,
                transform_box,
                node_vb,
                &empty_overrides,
            );
            for (prop, end_val) in evaluated {
                if prop == "transform" {
                    let static_tf = static_node
                        .and_then(|s| s.attribute("transform"))
                        .or_else(|| n.attribute("transform"))
                        .unwrap_or("")
                        .trim();
                    let static_mat = parse_svg_transform_matrix(static_tf);
                    let end_svg = css_transform_to_svg(
                        &end_val,
                        origin.as_deref(),
                        transform_box,
                        n,
                        css,
                        node_vb,
                        &empty_overrides,
                        None,
                    );
                    let end_mat = end_svg
                        .as_deref()
                        .map(parse_svg_transform_matrix)
                        .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                    if !matrices_close(end_mat, static_mat) {
                        return true;
                    }
                } else {
                    let rest_val = static_node
                        .and_then(|s| s.attribute(prop.as_str()))
                        .map(str::to_owned)
                        .unwrap_or_else(|| neutral_css_value(&prop, &end_val, n, css));
                    if !attr_values_equal(&end_val, &rest_val) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Parses an SVG document once and returns both its playback specification and static rest anchor.
#[allow(dead_code)]
pub(crate) fn inspect_svg_animation_with_anchor(
    raw_svg: &str,
    static_svg: Option<&str>,
) -> Option<(AnimationSpec, RestAnchor)> {
    let resolved = svg::resolve_css_var_fallbacks(raw_svg);
    let doc = Document::parse_with_options(
        resolved.as_ref(),
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ).ok()?;
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    let details = inspect_parsed(&doc, &css, &schedule)?;
    let anchor = if details.spec.loops() {
        if needs_mid_cycle_static_pose(&doc, &css, &schedule) {
            RestAnchor::LoopPhase(0.35)
        } else {
            RestAnchor::Start
        }
    } else if matches!(details.spec.mode, PlaybackMode::OneShot { .. }) {
        if is_draw_in_oneshot(&doc, &css, &schedule) {
            RestAnchor::End
        } else {
            let static_doc = static_svg.and_then(|s| Document::parse(s).ok());
            if !has_displaced_freeze_end(&doc, static_doc.as_ref(), &css, &schedule) {
                RestAnchor::End
            } else {
                RestAnchor::Start
            }
        }
    } else {
        RestAnchor::Start
    };
    Some((details.spec, anchor))
}

/// Determines where the static resting pose aligns on an animated SVG's timeline.
#[allow(dead_code)]
pub fn inspect_svg_rest_anchor(raw_svg: &str, static_svg: Option<&str>) -> RestAnchor {
    inspect_svg_animation_with_anchor(raw_svg, static_svg)
        .map_or(RestAnchor::Start, |(_, anchor)| anchor)
}

/// Samples a representative mid-cycle still pose for looping SVG animations
/// whose un-animated markup would otherwise collapse (CSS `@keyframes` loops
/// or SMIL loops animating geometry / dash attributes such as `r`, `cx`, `width`,
/// `height`, `stroke-dasharray`, `stroke-dashoffset`).
///
/// Returns `None` for non-animated icons, one-shot animations, and pure
/// transform/opacity loops (whose authored resting `static_svg` is already
/// complete and unclipped).
pub fn sample_static_pose(raw_svg: &str, color: Option<Rgb>) -> Option<String> {
    let recolored;
    let resolved;
    let source = match color {
        Some(rgb) => {
            recolored = svg::recolor_adaptive(raw_svg, rgb);
            recolored.as_str()
        }
        None => {
            resolved = svg::resolve_css_var_fallbacks(raw_svg);
            resolved.as_ref()
        }
    };
    let doc = Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ).ok()?;
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    let details = inspect_parsed(&doc, &css, &schedule)?;
    if !details.spec.loops() || !needs_mid_cycle_static_pose(&doc, &css, &schedule) {
        return None;
    }
    let duration_secs = match details.spec.mode {
        PlaybackMode::IntroLoop { loop_ms, .. } => (loop_ms / 1000.0).max(0.05),
        _ => (details.spec.duration_ms() / 1000.0).max(0.05),
    };
    let time = details.loop_steady_offset + duration_secs * 0.35;
    let root = doc.root_element();
    let view_box = parse_view_box(root);
    Some(render_node_at(root, time, &css, &schedule, view_box))
}

fn parse_view_box(root: Node<'_, '_>) -> [f32; 4] {
    if let Some(vb) = root.attribute("viewBox")
        && let ParsedViewBox::Valid(v) = parse_strict_viewbox_str(vb)
    {
        return v;
    }
    let w = root.attribute("width").and_then(parse_f32_prefix).unwrap_or(24.0);
    let h = root.attribute("height").and_then(parse_f32_prefix).unwrap_or(24.0);
    [0.0, 0.0, w, h]
}

/// Returns a reliable user-space `viewBox` only when authored explicitly or derivable
/// from pure CSS-pixel `width`/`height` attributes (never physical units like `1in`).
fn reliable_view_box(root: Node<'_, '_>) -> Option<[f32; 4]> {
    if let Some(vb) = root.attribute("viewBox") {
        return match parse_strict_viewbox_str(vb) {
            ParsedViewBox::Valid(v) => Some(v),
            ParsedViewBox::ZeroDisabled => None,
            ParsedViewBox::Missing | ParsedViewBox::Invalid => {
                let w = root.attribute("width").and_then(parse_px_attr)?;
                let h = root.attribute("height").and_then(parse_px_attr)?;
                (w > 0.0 && h > 0.0).then_some([0.0, 0.0, w, h])
            }
        };
    }
    let w = root.attribute("width").and_then(parse_px_attr)?;
    let h = root.attribute("height").and_then(parse_px_attr)?;
    (w > 0.0 && h > 0.0).then_some([0.0, 0.0, w, h])
}

#[inline]
fn is_svg_ns_element(node: Node<'_, '_>) -> bool {
    matches!(
        node.tag_name().namespace(),
        None | Some("http://www.w3.org/2000/svg")
    )
}

fn collect_smil_targets<'a>(
    doc: &'a Document<'a>,
) -> HashMap<NodeId, Vec<(usize, Node<'a, 'a>)>> {
    let mut by_id: HashMap<&str, NodeId> = HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.insert(id, n.id());
        }
    }
    let mut map: HashMap<NodeId, Vec<(usize, Node<'a, 'a>)>> = HashMap::new();
    for (doc_order, n) in doc.descendants().filter(|n| n.is_element()).enumerate() {
        if !is_svg_ns_element(n) || !ANIMATION_TAGS.contains(&n.tag_name().name()) {
            continue;
        }
        let target_id = if let Some(href) = n
            .attribute("href")
            .or_else(|| n.attribute(("http://www.w3.org/1999/xlink", "href")))
        {
            let Some(id_ref) = href.trim().strip_prefix('#') else {
                continue;
            };
            let Some(&tid) = by_id.get(id_ref) else {
                continue;
            };
            tid
        } else if let Some(parent) = n.parent_element() {
            parent.id()
        } else {
            continue;
        };
        map.entry(target_id).or_default().push((doc_order, n));
    }
    map
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct InheritedStroke {
    stroke: Option<String>,
    stroke_width: Option<String>,
    stroke_linecap: Option<String>,
    stroke_linejoin: Option<String>,
    stroke_miterlimit: Option<String>,
}

fn render_node_at(
    node: Node<'_, '_>,
    time: f32,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
    view_box: [f32; 4],
) -> String {
    let doc = node.document();
    let smil_targets = collect_smil_targets(doc);
    let dash_rules = crate::svg::parse_dash_css_rules(doc);
    let pl_attr_css = crate::svg::parse_path_length_attr_css(doc);
    let allow_pl_rewrite = !pl_attr_css
        .as_ref()
        .is_some_and(|c| c.has_style_attr_selector || c.has_unsafe_path_length_selector);
    let strip_dash_important = allow_pl_rewrite
        && crate::svg::has_any_important_dash(&dash_rules)
        && doc.descendants().filter(|n| n.is_element()).any(|n| {
            let has_pl = n.attribute("pathLength").is_some()
                || smil_targets.get(&n.id()).is_some_and(|tracks| {
                    tracks.iter().any(|(_, c)| {
                        matches!(c.tag_name().name(), "animate" | "set")
                            && c.attribute("attributeName")
                                .is_some_and(|a| a.trim().eq_ignore_ascii_case("pathLength"))
                    })
                });
            has_pl && crate::svg::resolve_node_local_dash_props(n, &dash_rules).has_css_important
        });
    let mut out = String::with_capacity(512);
    let root_stroke = InheritedStroke::default();
    let mut emitted_styles: HashMap<NodeId, String> = HashMap::new();
    write_element(
        &mut out,
        node,
        time,
        css,
        &smil_targets,
        &dash_rules,
        pl_attr_css.as_ref(),
        allow_pl_rewrite,
        strip_dash_important,
        &(None, None),
        &root_stroke,
        &mut emitted_styles,
        schedule,
        view_box,
        None,
        true,
        0,
    );
    out
}

/// Combines looping track periods via exact all-track LCM (at 10 ms granularity)
/// when the combined cycle fits both the 12-second synthetic-expansion ceiling and
/// the temporal sampling ratio (`lcm / min_period <= 8.0`, guaranteeing >= 7.5
/// frames per fastest cycle at 60 frames).
///
/// Single or exact-harmonic slow tracks (e.g. `my-location-loop` `30s`, `cog-off`
/// `[6s, 30s]`, `gauge-loop` `15s`) keep their full `max_dur` up to 60s. Multi-track
/// coprime or high-ratio combinations (e.g. `svg-loaders/circles` `[2.5s, 8s]` -> LCM
/// 40s, `lucide-animated/spray-can` `[1.05..1.35s]`) fall back to `max_dur` rather
/// than accepting a partial LCM or aliasing fast orbits into 60 frames.
fn combine_loop_periods(periods: &[f32]) -> f32 {
    const MAX_SYNTHETIC_LCM_CS: u64 = 1200; // 12.0s cap for multi-track LCM expansion
    const MAX_LCM_RATIO: f32 = 8.0; // keeps >= 7.5 frames/cycle for fastest track at 60 frames

    let mut min_dur = f32::INFINITY;
    let mut max_dur = 0.0_f32;
    let mut all_lcm_cs: Option<u64> = Some(1);
    let mut valid_count = 0usize;

    for &p in periods {
        if !p.is_finite() || p <= 0.0 {
            continue;
        }
        valid_count += 1;
        min_dur = min_dur.min(p);
        max_dur = max_dur.max(p);
        let cs = (p * 100.0).round().max(1.0) as u64;
        all_lcm_cs = all_lcm_cs.and_then(|acc| {
            let g = gcd_u64(acc, cs);
            let next = acc.checked_mul(cs / g)?;
            (next <= MAX_SYNTHETIC_LCM_CS).then_some(next)
        });
    }

    if valid_count == 0 {
        return 0.0;
    }
    if valid_count == 1 || (max_dur - min_dur).abs() <= 1e-6 {
        return max_dur;
    }

    if let Some(lcm_cs) = all_lcm_cs {
        let lcm_secs = lcm_cs as f32 / 100.0;
        if lcm_secs > max_dur && lcm_secs / min_dur.max(0.01) <= MAX_LCM_RATIO {
            return lcm_secs;
        }
    }
    max_dur
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn resolve_element_css_cascade(node: Node<'_, '_>, css: &CssStyleInfo, depth: usize) -> CssAnimCascade {
    let mut matched: Vec<((u16, u16, u16), usize, &CssRule)> = Vec::new();
    for (rule_idx, rule) in css.rules.iter().enumerate() {
        let best_spec = rule
            .selectors
            .iter()
            .filter_map(|sel| {
                selector_specificity_if_matches_hover_ns(sel, node, rule.namespaces.as_ref())
            })
            .max();
        if let Some(spec) = best_spec {
            matched.push((spec, rule_idx, rule));
        }
    }
    matched.sort_by_key(|&(spec, rule_idx, _)| (spec, rule_idx));
    let inline_decl = node.attribute("style").map(|style_attr| {
        let decls = parse_declarations_ordered(style_attr);
        parse_css_anim_decl(&decls)
    });
    let mut cascade = CssAnimCascade::default();
    // CSS Cascade Level 4: normal declarations (stylesheet by specificity/order, then inline),
    // followed by `!important` declarations (stylesheet by specificity/order, then inline).
    for only_important in [false, true] {
        for &(_, _, rule) in &matched {
            cascade.apply(&rule.decl, only_important);
        }
        if let Some(ref idecl) = inline_decl
            && !idecl.is_empty()
        {
            cascade.apply(idecl, only_important);
        }
    }
    let mask = cascade.inherit_mask;
    if mask != 0 {
        let parent_cascade = if depth < MAX_SVG_DOM_DEPTH {
            node.parent_element()
                .map(|parent| resolve_element_css_cascade(parent, css, depth + 1))
        } else {
            None
        };
        if (mask & ANIM_INH_NAMES) != 0 {
            cascade.names = parent_cascade
                .as_ref()
                .map(|pc| pc.names.clone())
                .unwrap_or_default();
        }
        if (mask & ANIM_INH_DURATIONS) != 0 {
            cascade.durations = parent_cascade
                .as_ref()
                .filter(|pc| !pc.durations.is_empty())
                .map(|pc| pc.durations.clone())
                .unwrap_or_else(|| vec![0.0]);
        }
        if (mask & ANIM_INH_DELAYS) != 0 {
            cascade.delays = parent_cascade
                .as_ref()
                .filter(|pc| !pc.delays.is_empty())
                .map(|pc| pc.delays.clone())
                .unwrap_or_else(|| vec![0.0]);
        }
        if (mask & ANIM_INH_ITERATIONS) != 0 {
            cascade.iterations = parent_cascade
                .as_ref()
                .filter(|pc| !pc.iterations.is_empty())
                .map(|pc| pc.iterations.clone())
                .unwrap_or_else(|| vec![(false, 1.0)]);
        }
        if (mask & ANIM_INH_EASINGS) != 0 {
            cascade.easings = parent_cascade
                .as_ref()
                .filter(|pc| !pc.easings.is_empty())
                .map(|pc| pc.easings.clone())
                .unwrap_or_else(|| vec![CssEasing::default()]);
        }
        if (mask & ANIM_INH_DIRECTIONS) != 0 {
            cascade.directions = parent_cascade
                .as_ref()
                .filter(|pc| !pc.directions.is_empty())
                .map(|pc| pc.directions.clone())
                .unwrap_or_else(|| vec![CssDirection::Normal]);
        }
        if (mask & ANIM_INH_FILL_MODES) != 0 {
            cascade.fill_modes = parent_cascade
                .as_ref()
                .filter(|pc| !pc.fill_modes.is_empty())
                .map(|pc| pc.fill_modes.clone())
                .unwrap_or_else(|| {
                    vec![CssFillMode {
                        forwards: false,
                        backwards: false,
                    }]
                });
        }
        if (mask & ANIM_INH_PLAY_STATES) != 0 {
            cascade.play_states = parent_cascade
                .as_ref()
                .filter(|pc| !pc.play_states.is_empty())
                .map(|pc| pc.play_states.clone())
                .unwrap_or_else(|| vec![false]);
        }
        cascade.inherit_mask = 0;
    }
    cascade
}

fn resolve_element_css(
    node: Node<'_, '_>,
    css: &CssStyleInfo,
) -> (Vec<CssAnimBinding>, Option<String>, CssTransformBox) {
    resolve_element_css_cascade(node, css, 0).materialize()
}

fn node_has_important_stylesheet_prop_with_styles(
    node: Node<'_, '_>,
    prop: &str,
    css: &CssStyleInfo,
    emitted_styles: Option<&HashMap<NodeId, String>>,
) -> bool {
    for rule in &css.static_rules {
        let matches_rule = rule.selectors.iter().any(|s| match emitted_styles {
            Some(overrides) => selector_specificity_if_matches_with_styles_ns(
                s,
                node,
                overrides,
                rule.namespaces.as_ref(),
            )
            .is_some(),
            None => {
                selector_specificity_if_matches_ns(s, node, rule.namespaces.as_ref()).is_some()
            }
        });
        if !matches_rule {
            continue;
        }
        if rule
            .decls
            .iter()
            .any(|(p, _, imp)| *imp && p.eq_ignore_ascii_case(prop))
        {
            return true;
        }
    }
    false
}

fn node_has_important_css_prop_with_styles(
    node: Node<'_, '_>,
    prop: &str,
    css: &CssStyleInfo,
    emitted_styles: Option<&HashMap<NodeId, String>>,
) -> bool {
    let style_opt = if let Some(overrides) = emitted_styles
        && let Some(st) = overrides.get(&node.id())
    {
        (!st.is_empty()).then_some(st.as_str())
    } else {
        node.attribute("style")
    };
    if let Some(style) = style_opt
        && parse_css_decls(style)
            .iter()
            .any(|d| d.important && d.name.eq_ignore_ascii_case(prop))
    {
        return true;
    }
    node_has_important_stylesheet_prop_with_styles(node, prop, css, emitted_styles)
}

fn node_has_important_css_prop(node: Node<'_, '_>, prop: &str, css: &CssStyleInfo) -> bool {
    node_has_important_css_prop_with_styles(node, prop, css, None)
}

const MAX_SVG_DOM_DEPTH: usize = 128;

fn parse_discard_begin_time(node: Node<'_, '_>, schedule: &SmilSchedule) -> Option<SmilTime> {
    let begins = if node.attribute("begin").is_some_and(|b| !b.trim().is_empty()) {
        parse_begin_all(node.attribute("begin"), &schedule.id_timings)
    } else {
        vec![SmilBegin {
            time: SmilTime::ZERO,
            strict_after: None,
            is_cyclic: false,
        }]
    };
    begins
        .into_iter()
        .map(|b| b.time)
        .filter(|t| t.is_finite())
        .min()
}

fn is_discarded_at_smil(
    node: Node<'_, '_>,
    time: SmilTime,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    schedule: &SmilSchedule,
    depth: u8,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let Some(tracks) = smil_targets.get(&node.id()) else {
        return false;
    };
    tracks.iter().any(|&(_, child)| {
        is_svg_ns_element(child)
            && child.tag_name().name() == "discard"
            && parse_discard_begin_time(child, schedule).is_some_and(|bt| {
                bt <= time
                    && !is_node_or_ancestor_discarded_at_smil(
                        child,
                        bt,
                        smil_targets,
                        schedule,
                        depth + 1,
                    )
            })
    })
}

fn is_node_or_ancestor_discarded_at_smil(
    node: Node<'_, '_>,
    time: SmilTime,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    schedule: &SmilSchedule,
    depth: u8,
) -> bool {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n.is_element() && is_discarded_at_smil(n, time, smil_targets, schedule, depth) {
            return true;
        }
        cur = n.parent();
    }
    false
}

fn is_discarded_at(
    node: Node<'_, '_>,
    time: f32,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    schedule: &SmilSchedule,
) -> bool {
    let Some(tracks) = smil_targets.get(&node.id()) else {
        return false;
    };
    tracks.iter().any(|&(_, child)| {
        is_svg_ns_element(child)
            && child.tag_name().name() == "discard"
            && parse_discard_begin_time(child, schedule).is_some_and(|bt| {
                SmilTime::reached_by_f32(time, bt)
                    && !is_node_or_ancestor_discarded_at_smil(child, bt, smil_targets, schedule, 0)
            })
    })
}

struct WriteElemOpenState {
    next_inherited_dash: (Option<String>, Option<String>),
    next_inherited_stroke: InheritedStroke,
    root_wrapper_transform: Option<String>,
    node_reliable_vb: Option<[f32; 4]>,
    keep_ws: bool,
}

#[allow(clippy::too_many_arguments)]
fn write_element(
    out: &mut String,
    node: Node<'_, '_>,
    time: f32,
    css: &CssStyleInfo,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    dash_rules: &[crate::svg::DashCssRule],
    pl_attr_css: Option<&crate::svg::PathLengthAttrCss>,
    allow_pl_rewrite: bool,
    strip_dash_important: bool,
    inherited_dash: &(Option<String>, Option<String>),
    inherited_stroke: &InheritedStroke,
    emitted_styles: &mut HashMap<NodeId, String>,
    schedule: &SmilSchedule,
    view_box: [f32; 4],
    parent_reliable_vb: Option<[f32; 4]>,
    is_root: bool,
    depth: usize,
) {
    if depth >= MAX_SVG_DOM_DEPTH {
        return;
    }
    let Some(state) = write_element_open(
        out,
        node,
        time,
        css,
        smil_targets,
        dash_rules,
        pl_attr_css,
        allow_pl_rewrite,
        strip_dash_important,
        inherited_dash,
        inherited_stroke,
        emitted_styles,
        schedule,
        view_box,
        parent_reliable_vb,
        is_root,
    ) else {
        return;
    };

    out.push('>');
    let root_wrapper_g_qname = state.root_wrapper_transform.as_ref().map(|_| {
        if let Some(ns) = node.tag_name().namespace()
            && let Some(prefix) = node.lookup_prefix(ns)
            && !prefix.is_empty()
        {
            format!("{prefix}:g")
        } else {
            "g".to_owned()
        }
    });
    if let (Some(wrapper_t), Some(g_qname)) =
        (&state.root_wrapper_transform, &root_wrapper_g_qname)
    {
        out.push('<');
        out.push_str(g_qname);
        push_attr(out, "transform", wrapper_t);
        out.push('>');
    }
    let child_view_box = state.node_reliable_vb.unwrap_or(view_box);
    for child in node.children() {
        if child.is_element() {
            write_element(
                out,
                child,
                time,
                css,
                smil_targets,
                dash_rules,
                pl_attr_css,
                allow_pl_rewrite,
                strip_dash_important,
                &state.next_inherited_dash,
                &state.next_inherited_stroke,
                emitted_styles,
                schedule,
                child_view_box,
                state.node_reliable_vb,
                false,
                depth + 1,
            );
        } else if child.is_text()
            && let Some(txt) = child.text()
            && (if state.keep_ws {
                !txt.is_empty()
            } else {
                !txt.trim().is_empty()
            })
        {
            escape_xml_text(out, txt);
        }
    }
    if let Some(ref g_qname) = root_wrapper_g_qname {
        out.push_str("</");
        out.push_str(g_qname);
        out.push('>');
    }
    out.push_str("</");
    crate::svg::write_elem_qname(out, node);
    out.push('>');
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_element_open(
    out: &mut String,
    node: Node<'_, '_>,
    time: f32,
    css: &CssStyleInfo,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    dash_rules: &[crate::svg::DashCssRule],
    pl_attr_css: Option<&crate::svg::PathLengthAttrCss>,
    allow_pl_rewrite: bool,
    strip_dash_important: bool,
    inherited_dash: &(Option<String>, Option<String>),
    inherited_stroke: &InheritedStroke,
    emitted_styles: &mut HashMap<NodeId, String>,
    schedule: &SmilSchedule,
    view_box: [f32; 4],
    parent_reliable_vb: Option<[f32; 4]>,
    is_root: bool,
) -> Option<WriteElemOpenState> {
    let tag = node.tag_name().name();
    if is_svg_ns_element(node) && ANIMATION_TAGS.contains(&tag) {
        return None;
    }
    if !is_root && is_discarded_at(node, time, smil_targets, schedule) {
        return None;
    }

    if tag == "style" {
        let raw_style = crate::svg::element_text_content(node);
        let mut cleaned = strip_animation_css(&raw_style, node.document(), css, time);
        if strip_dash_important {
            cleaned = strip_important_from_style_text_for(&cleaned, |p| {
                p.eq_ignore_ascii_case("stroke-dasharray")
                    || p.eq_ignore_ascii_case("stroke-dashoffset")
            });
        }
        if !cleaned.trim().is_empty() {
            // R38-05: Preserve the `<style>` element's original qualified name and namespaces
            // (e.g. `<s:style>`) when the document declares a non-SVG default namespace.
            out.push('<');
            crate::svg::write_elem_qname(out, node);
            crate::svg::write_element_namespaces(out, node, false);
            for attr in node.attributes() {
                let q = if let Some(ns) = attr.namespace()
                    && let Some(prefix) = node.lookup_prefix(ns)
                    && !prefix.is_empty()
                {
                    format!("{prefix}:{}", attr.name())
                } else {
                    attr.name().to_owned()
                };
                push_attr(out, &q, attr.value());
            }
            out.push('>');
            escape_xml_text(out, &cleaned);
            out.push_str("</");
            crate::svg::write_elem_qname(out, node);
            out.push('>');
        }
        return None;
    }

    let transform_attr_name = if tag == "pattern" {
        "patternTransform"
    } else if tag == "linearGradient" || tag == "radialGradient" {
        "gradientTransform"
    } else {
        "transform"
    };

    // Collect animated attribute overrides from SMIL child elements using SMIL sandwich priority:
    // active intervals beat frozen intervals; among equal states, most recently started wins.
    let mut smil_attr_contribs: HashMap<String, Vec<SmilTransformContrib>> = HashMap::new();
    let mut transform_base = node.attribute(transform_attr_name).map(str::to_owned);
    let mut smil_transform_contribs: Vec<SmilTransformContrib> = Vec::new();
    // R38-03: `<animateMotion>` produces a supplemental transform independent of `<animateTransform>`
    // replacement competition; resolve and post-multiply it separately.
    let mut smil_motion_contribs: Vec<SmilTransformContrib> = Vec::new();

    if let Some(tracks) = smil_targets.get(&node.id()) {
        for &(doc_order, child) in tracks {
            if is_node_or_ancestor_discarded(child, time, smil_targets, schedule) {
                continue;
            }
            if let Some(track) = parse_smil_track(child, schedule) {
                if let Some(path_d) = &track.motion_path {
                    let live_mpath_d = resolve_mpath_d_at(
                        child,
                        time,
                        css,
                        smil_targets,
                        schedule,
                        view_box,
                    );
                    let eff_path_d = live_mpath_d.as_deref().unwrap_or(path_d.as_str());
                    if let Some((is_active, started_at, t, cycle_idx)) =
                        track.timing.eval_smil_with_cycle(time)
                        && let Some((mut x, mut y, tangent_deg)) =
                            sample_motion_track_at(&track, eff_path_d, t)
                    {
                        if track.accumulate_sum
                            && cycle_idx > 0
                            && let Some((ex, ey, _)) =
                                sample_motion_track_at(&track, eff_path_d, 1.0)
                        {
                            x += ex * cycle_idx as f32;
                            y += ey * cycle_idx as f32;
                        }
                        smil_motion_contribs.push(SmilTransformContrib {
                            is_active,
                            started_at,
                            doc_order,
                            additive_sum: track.additive_sum,
                            to_only_progress: None,
                            value: format_motion_transform(x, y, tangent_deg, track.motion_rotate),
                        });
                    }
                } else if track.values.len() == 2 && track.values[0].is_empty() {
                    if let Some((is_active, started_at, t)) = track.timing.eval_smil(time) {
                        let prog = smil_segment_progress(&track, t);
                        if let Some(kind) = &track.transform_type {
                            smil_transform_contribs.push(SmilTransformContrib {
                                is_active,
                                started_at,
                                doc_order,
                                additive_sum: false,
                                to_only_progress: Some(prog),
                                value: format_smil_transform(kind, &track.values[1]),
                            });
                        } else if let Some(attr_key) =
                            canonical_smil_attr_key(node, child, &track.attr)
                        {
                            smil_attr_contribs
                                .entry(attr_key)
                                .or_default()
                                .push(SmilTransformContrib {
                                    is_active,
                                    started_at,
                                    doc_order,
                                    additive_sum: false,
                                    to_only_progress: Some(prog),
                                    value: track.values[1].clone(),
                                });
                        }
                    }
                } else if let Some((is_active, started_at, val)) = {
                    let base_val = if let Some(kind) = &track.transform_type {
                        if kind.eq_ignore_ascii_case("scale") {
                            "1".to_owned()
                        } else {
                            "0".to_owned()
                        }
                    } else {
                        smil_base_attr_value(node, track.attr.as_str(), css)
                    };
                    let smil_vb = smil_attr_ref_box(node, view_box);
                    evaluate_smil_track_timed(&track, time, Some(base_val.as_str()), smil_vb)
                } {
                    if let Some(kind) = &track.transform_type {
                        let formatted = format_smil_transform(kind, &val);
                        smil_transform_contribs.push(SmilTransformContrib {
                            is_active,
                            started_at,
                            doc_order,
                            additive_sum: track.additive_sum,
                            to_only_progress: None,
                            value: formatted,
                        });
                    } else if track.attr.eq_ignore_ascii_case(transform_attr_name) {
                        smil_transform_contribs.push(SmilTransformContrib {
                            is_active,
                            started_at,
                            doc_order,
                            additive_sum: track.additive_sum,
                            to_only_progress: None,
                            value: val,
                        });
                    } else if let Some(attr_key) = canonical_smil_attr_key(node, child, &track.attr)
                    {
                        smil_attr_contribs
                            .entry(attr_key)
                            .or_default()
                            .push(SmilTransformContrib {
                                is_active,
                                started_at,
                                doc_order,
                                additive_sum: track.additive_sum,
                                to_only_progress: None,
                                value: val,
                            });
                    }
                }
            }
        }
    }

    let local_dash = crate::svg::resolve_node_local_dash_props(node, dash_rules);

    let smil_vb = smil_attr_ref_box(node, view_box);
    let mut attr_overrides: HashMap<String, String> = smil_attr_contribs
        .into_iter()
        .filter(|(k, _)| {
            !(k.eq_ignore_ascii_case("stroke-dasharray") && local_dash.da_important)
                && !(k.eq_ignore_ascii_case("stroke-dashoffset") && local_dash.do_important)
        })
        .map(|(k, mut contribs)| {
            let resolved = resolve_smil_attr_contribs(k.as_str(), &mut contribs, smil_vb, || {
                smil_base_attr_value(node, k.as_str(), css)
            });
            (k, resolved)
        })
        .collect();
    let (mut replaced_transform, mut transform_extra) =
        resolve_smil_transforms(&mut smil_transform_contribs, transform_base.as_deref());
    let (motion_rep, motion_extra) = resolve_smil_transforms(&mut smil_motion_contribs, None);
    if let Some(m) = motion_rep {
        transform_extra.push(m);
    }
    transform_extra.extend(motion_extra);

    // Collect animated attribute overrides from cascaded CSS rules and inline `style`.
    // Per CSS Cascade Level 4, author `!important` declarations outrank CSS animations;
    // among animations, the last active animation wins per property.
    // Evaluate all non-transform properties across every active CSS animation BEFORE
    // evaluating `transform`, so independent animations (e.g. `move, widen`) feed final
    // effective stroke/geometry attributes into `transform-box: stroke-box` / `fill-box`
    // regardless of declaration order.
    let mut css_transform: Option<String> = None;
    let mut animated_css_origin = false;
    let (css_anims, mut css_origin, css_tbox) = resolve_element_css(node, css);
    let mut css_anim_base_overrides = if !css_anims.is_empty() {
        let pre_anim_stroke =
            resolve_node_inherited_stroke(node, css, &attr_overrides, inherited_stroke);
        Some(build_ref_box_overrides(&attr_overrides, &pre_anim_stroke))
    } else {
        None
    };
    for anim in &css_anims {
        let Some(frames) = css.keyframes.get(&anim.name) else {
            continue;
        };
        let base_ov = css_anim_base_overrides.as_ref().unwrap_or(&attr_overrides);
        let evaluated = evaluate_css_animation_pass(
            anim,
            frames,
            time,
            node,
            css,
            css_tbox,
            view_box,
            base_ov,
            None,
            false,
        );
        for (prop, value) in evaluated {
            if prop == "transform-origin" || prop == "-webkit-transform-origin" {
                if !node_has_important_css_prop(node, &prop, css) {
                    css_origin = Some(value);
                    animated_css_origin = true;
                }
            } else if prop != "transform" && prop != "transform-box" {
                if (prop.eq_ignore_ascii_case("stroke-dasharray") && local_dash.da_important)
                    || (prop.eq_ignore_ascii_case("stroke-dashoffset") && local_dash.do_important)
                    || node_has_important_css_prop(node, &prop, css)
                {
                    continue;
                }
                let sanitized = sanitize_svg_attr_value(&prop, value);
                if let Some(ref mut bov) = css_anim_base_overrides {
                    bov.insert(prop.clone(), sanitized.clone());
                }
                attr_overrides.insert(prop.clone(), sanitized);
            }
        }
    }
    let next_inherited_stroke =
        resolve_node_inherited_stroke(node, css, &attr_overrides, inherited_stroke);
    let transform_blocked_by_important = node_has_important_css_prop(node, "transform", css)
        || node_has_important_css_prop(node, "-webkit-transform", css);
    let has_smil_transform = replaced_transform.is_some() || !transform_extra.is_empty();
    let ref_box_overrides =
        if (!transform_blocked_by_important && !css_anims.is_empty()) || has_smil_transform {
            Some(build_ref_box_overrides(&attr_overrides, &next_inherited_stroke))
        } else {
            None
        };
    let tf_overrides = ref_box_overrides.as_ref().unwrap_or(&attr_overrides);
    let cached_ref_box = if ((!transform_blocked_by_important && !css_anims.is_empty())
        || has_smil_transform)
        && matches!(css_tbox, CssTransformBox::FillBox | CssTransformBox::StrokeBox)
    {
        let anim_ctx = AnimRefBoxCtx {
            time,
            smil_targets,
            schedule,
            inherited_stroke: &next_inherited_stroke,
        };
        Some(resolve_transform_reference_box_with_ctx(
            css_tbox,
            node,
            css,
            view_box,
            tf_overrides,
            Some(anim_ctx),
        ))
    } else {
        None
    };
    if !transform_blocked_by_important {
        let mut stacked_tf_overrides: Option<HashMap<String, String>> = None;
        for anim in &css_anims {
            let Some(frames) = css.keyframes.get(&anim.name) else {
                continue;
            };
            let ov_ref = stacked_tf_overrides.as_ref().unwrap_or(tf_overrides);
            let evaluated = evaluate_css_animation_pass(
                anim,
                frames,
                time,
                node,
                css,
                css_tbox,
                view_box,
                ov_ref,
                cached_ref_box,
                true,
            );
            if let Some(value) = evaluated.get("transform") {
                css_transform = Some(value.clone());
                if css_anims.len() > 1 {
                    stacked_tf_overrides
                        .get_or_insert_with(|| tf_overrides.clone())
                        .insert("transform".to_owned(), value.clone());
                }
            }
        }
    }

    // When `transform-origin` is animated on an element with a static transform (without
    // animating `transform` itself), re-wrap the static transform around the animated origin.
    if css_transform.is_none()
        && animated_css_origin
        && replaced_transform.is_none()
        && let Some(static_tf) = resolve_local_static_prop_value(node, "transform", css, true)
            .or_else(|| resolve_local_static_prop_value(node, "-webkit-transform", css, false))
            .or_else(|| transform_base.clone())
        && !static_tf.trim().is_empty()
        && !is_css_none_transform_keyword(static_tf.trim())
    {
        css_transform = Some(static_tf);
    }

    let has_css_transform = css_transform.is_some();
    // Per CSS Transforms / SVG2 spec, CSS `transform` overrides the SVG `transform` presentation attribute,
    // including explicit `transform: none`/`initial`/`unset` clearing any XML `transform` to identity.
    if let Some(ct) = css_transform {
        if is_css_none_transform_keyword(ct.trim()) {
            replaced_transform = Some(String::new());
        } else if let Some(svg_t) = css_transform_to_svg(
            &ct,
            css_origin.as_deref(),
            css_tbox,
            node,
            css,
            view_box,
            tf_overrides,
            cached_ref_box,
        ) {
            replaced_transform = Some(svg_t);
        }
    }

    let mut static_css_tf_baked = false;
    // When `<animateMotion>` or additive `<animateTransform>` runs on an element with a static
    // CSS `transform` (and no animated CSS `transform`), preserve the static CSS transform as the
    // base transform before post-multiplying the supplemental SMIL transforms.
    if !has_css_transform
        && replaced_transform.is_none()
        && !transform_extra.is_empty()
        && transform_attr_name == "transform"
        && let Some(static_tf) = resolve_local_static_prop_value(node, "transform", css, true)
            .or_else(|| resolve_local_static_prop_value(node, "-webkit-transform", css, false))
    {
        let trimmed = static_tf.trim();
        if is_css_none_transform_keyword(trimmed) {
            transform_base = None;
            static_css_tf_baked = true;
        } else if !trimmed.is_empty()
            && let Some(svg_t) = css_transform_to_svg(
                trimmed,
                css_origin.as_deref(),
                css_tbox,
                node,
                css,
                view_box,
                tf_overrides,
                cached_ref_box,
            )
        {
            transform_base = Some(svg_t);
            static_css_tf_baked = true;
        }
    }

    let has_animated_transform = replaced_transform.is_some() || !transform_extra.is_empty();
    let mut final_transform = compose_transforms(transform_base.take(), replaced_transform, &transform_extra);
    let mut baked_smil_origin = static_css_tf_baked;
    if !has_css_transform
        && !static_css_tf_baked
        && has_animated_transform
        && let Some(ref ft) = final_transform
        && !ft.trim().is_empty()
        && let Some(orig_str) = attr_overrides
            .get("transform-origin")
            .map(String::as_str)
            .or(css_origin.as_deref())
            .or_else(|| node.attribute("transform-origin"))
    {
        let (ox, oy) = resolve_transform_origin(
            Some(orig_str),
            css_tbox,
            node,
            css,
            view_box,
            tf_overrides,
            cached_ref_box,
        );
        if ox.abs() > 1e-4 || oy.abs() > 1e-4 {
            final_transform = Some(format!(
                "translate({} {}) {ft} translate({} {})",
                fmt_num(ox),
                fmt_num(oy),
                fmt_num(-ox),
                fmt_num(-oy),
            ));
            baked_smil_origin = true;
        }
    }
    let clear_transform = has_animated_transform && final_transform.is_none();
    // When a matching `<style>` rule declares a static non-`!important` `transform` that
    // could remain in `<style>` (because another non-animated element shares that selector),
    // also emit an inline `style="transform:matrix(...);transform-origin:0 0"` (or `transform:none`)
    // override so the sampled transform beats the stylesheet rule.
    let mut inline_transform_override: Option<String> = None;
    let root_wrapper_transform = if is_root {
        final_transform
    } else {
        if has_animated_transform {
            let selector_has_static_target = |s: &str, ns: Option<&CssNamespaces>| {
                let mut saw_match = false;
                for other in node.document().descendants().filter(|n| n.is_element()) {
                    if selector_specificity_if_matches_ns(s, other, ns).is_some() {
                        saw_match = true;
                        if !element_has_active_transform_anim(other, css, time) {
                            return true;
                        }
                    }
                }
                !saw_match
            };
            let has_shared_static_css_tf = css.static_rules.iter().any(|rule| {
                let ns = rule.namespaces.as_ref();
                rule.decls.iter().any(|(p, _, imp)| {
                    !imp && (p == "transform" || p == "-webkit-transform")
                }) && rule.selectors.iter().any(|s| {
                    selector_specificity_if_matches_ns(s, node, ns).is_some()
                        && selector_has_static_target(s, ns)
                })
            });
            let sheet_has_surviving_static_tf = css.static_rules.iter().any(|rule| {
                let ns = rule.namespaces.as_ref();
                rule.decls.iter().any(|(p, _, imp)| {
                    (p == "transform" || p == "-webkit-transform")
                        && (*imp || rule.selectors.iter().any(|s| selector_has_static_target(s, ns)))
                })
            });
            let has_surviving_css_origin_or_box = sheet_has_surviving_static_tf
                && css.static_rules.iter().any(|rule| {
                    let ns = rule.namespaces.as_ref();
                    rule.decls.iter().any(|(p, _, _)| {
                        matches!(
                            p.as_str(),
                            "transform-origin" | "-webkit-transform-origin" | "transform-box"
                        )
                    }) && rule.selectors.iter().any(|s| {
                        selector_specificity_if_matches_ns(s, node, ns).is_some()
                            && selector_has_static_target(s, ns)
                    })
                });
            if !node_has_important_css_prop(node, "transform", css)
                && !node_has_important_css_prop(node, "-webkit-transform", css)
            {
                let origin_imp = if node_has_important_css_prop(node, "transform-origin", css)
                    || node_has_important_css_prop(node, "-webkit-transform-origin", css)
                {
                    " !important"
                } else {
                    ""
                };
                let box_imp = if node_has_important_css_prop(node, "transform-box", css) {
                    " !important"
                } else {
                    ""
                };
                if has_shared_static_css_tf {
                    if let Some(ref t) = final_transform {
                        let m = parse_svg_transform_matrix(t);
                        inline_transform_override = Some(format!(
                            "transform:matrix({},{},{},{},{},{});transform-origin:0 0{origin_imp};transform-box:view-box{box_imp}",
                            fmt_num(m[0]),
                            fmt_num(m[1]),
                            fmt_num(m[2]),
                            fmt_num(m[3]),
                            fmt_num(m[4]),
                            fmt_num(m[5]),
                        ));
                    } else {
                        inline_transform_override = Some("transform:none".to_owned());
                    }
                } else if has_surviving_css_origin_or_box && final_transform.is_some() {
                    // R36-09: Neutralize surviving standalone shared `transform-origin` /
                    // `transform-box` rules so CSS Transforms renderers never double-apply the
                    // origin already baked into the sampled SVG `transform` attribute.
                    inline_transform_override = Some(format!(
                        "transform-origin:0 0{origin_imp};transform-box:view-box{box_imp}"
                    ));
                }
            }
            if let Some(t) = final_transform {
                attr_overrides.insert(transform_attr_name.to_owned(), t);
            }
        }
        None
    };

    // Convert `pathLength`-normalized `stroke-dasharray` / `stroke-dashoffset`
    // into user-space geometric lengths and strip `pathLength`, because `usvg 0.48.1`
    // (used by NSH 0.10.0 on native targets) ignores `pathLength` during dash layout.
    // Track effective dash values top-down so animated parent `<g>` dashes flow into
    // child `pathLength` elements at `time`, and bake winning `<style> !important`
    // dashes onto non-`pathLength` siblings whenever `<style>` `!important` is stripped.
    let node_reliable_vb =
        child_reliable_view_box(node, parent_reliable_vb, Some(&attr_overrides));
    let resolve_effective_dash = |prop: &str,
                                  local: Option<(&str, bool)>,
                                  inherited: Option<&str>|
     -> (Option<String>, bool) {
        let initial = if prop == "stroke-dasharray" { "none" } else { "0" };
        if let Some(ov) = attr_overrides.get(prop) {
            let trimmed = ov.trim();
            if trimmed.eq_ignore_ascii_case("inherit") {
                return (Some(inherited.unwrap_or(initial).to_owned()), false);
            }
            return (Some(trimmed.to_owned()), true);
        }
        if let Some((val, from_local)) = local {
            if val.eq_ignore_ascii_case("inherit") {
                return (Some(inherited.unwrap_or(initial).to_owned()), false);
            }
            return (Some(val.to_owned()), from_local);
        }
        (inherited.map(str::to_owned), false)
    };
    let (eff_da, eff_da_local) = resolve_effective_dash(
        "stroke-dasharray",
        local_dash.dasharray,
        inherited_dash.0.as_deref(),
    );
    let (eff_do, eff_do_local) = resolve_effective_dash(
        "stroke-dashoffset",
        local_dash.dashoffset,
        inherited_dash.1.as_deref(),
    );
    let next_inherited_dash = (eff_da.clone(), eff_do.clone());
    let has_any_dash = eff_da.is_some() || eff_do.is_some();
    let keep_xml_dash_attrs =
        allow_pl_rewrite && pl_attr_css.is_some_and(|c| c.has_dash_attr_selector);
    let has_pl_selector = pl_attr_css.is_some_and(|c| c.has_path_length_selector);
    let path_length_scale = if allow_pl_rewrite {
        path_length_dash_scale(node, &attr_overrides, has_any_dash, node_reliable_vb)
            .filter(|&scale| can_scale_effective_dashes(eff_da.as_deref(), eff_do.as_deref(), scale))
    } else {
        None
    };
    let pl_dep_styles: Vec<String> = if allow_pl_rewrite
        && let Some(attr_css) = pl_attr_css
    {
        crate::svg::resolve_path_length_dependent_styles(node, attr_css)
            .into_iter()
            .filter(|(prop, _, _)| {
                !attr_overrides.contains_key(prop)
                    && !(path_length_scale.is_some()
                        && (prop.eq_ignore_ascii_case("stroke-dasharray")
                            || prop.eq_ignore_ascii_case("stroke-dashoffset")))
            })
            .map(|(prop, val, important)| {
                if important {
                    format!("{prop}:{val} !important")
                } else {
                    format!("{prop}:{val}")
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut injected_dash_styles: Vec<(&'static str, String)> = Vec::new();
    let mut replace_inline_da = false;
    let mut replace_inline_do = false;
    if let Some(scale) = path_length_scale {
        scale_animated_dash_overrides(&mut attr_overrides, scale);
        attr_overrides.retain(|k, _| !k.eq_ignore_ascii_case("pathLength"));
        if !attr_overrides.contains_key("stroke-dasharray")
            && let Some(val) = eff_da.as_deref()
        {
            if !eff_da_local {
                if let Some(scaled) = scale_dash_array_value(val, scale) {
                    injected_dash_styles.push(("stroke-dasharray", scaled));
                    replace_inline_da = true;
                } else if (strip_dash_important && local_dash.has_css_important) || has_pl_selector
                {
                    injected_dash_styles.push(("stroke-dasharray", val.to_owned()));
                    replace_inline_da = true;
                }
            } else if keep_xml_dash_attrs
                && !inline_style_declares_prop(node, "stroke-dasharray")
                && let Some(scaled) = scale_dash_array_value(val, scale)
            {
                injected_dash_styles.push(("stroke-dasharray", scaled));
            }
        }
        if !attr_overrides.contains_key("stroke-dashoffset")
            && let Some(val) = eff_do.as_deref()
        {
            if !eff_do_local {
                if let Some(scaled) = scale_dash_offset_value(val, scale) {
                    injected_dash_styles.push(("stroke-dashoffset", scaled));
                    replace_inline_do = true;
                } else if (strip_dash_important && local_dash.has_css_important) || has_pl_selector
                {
                    injected_dash_styles.push(("stroke-dashoffset", val.to_owned()));
                    replace_inline_do = true;
                }
            } else if keep_xml_dash_attrs
                && !inline_style_declares_prop(node, "stroke-dashoffset")
                && let Some(scaled) = scale_dash_offset_value(val, scale)
            {
                injected_dash_styles.push(("stroke-dashoffset", scaled));
            }
        }
    } else if strip_dash_important && local_dash.has_css_important {
        if !attr_overrides.contains_key("stroke-dasharray")
            && matches!(local_dash.dasharray, Some((_, false)))
            && let Some(val) = eff_da.as_deref()
        {
            injected_dash_styles.push(("stroke-dasharray", val.to_owned()));
            replace_inline_da = true;
        }
        if !attr_overrides.contains_key("stroke-dashoffset")
            && matches!(local_dash.dashoffset, Some((_, false)))
            && let Some(val) = eff_do.as_deref()
        {
            injected_dash_styles.push(("stroke-dashoffset", val.to_owned()));
            replace_inline_do = true;
        }
    }

    out.push('<');
    crate::svg::write_elem_qname(out, node);

    let mut written_attrs: Vec<String> = Vec::new();
    crate::svg::write_element_namespaces(out, node, is_root);
    if is_root && !node.namespaces().any(|ns| ns.name().is_none()) {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    if is_root
        && node.attribute("viewBox").is_none()
        && !attr_overrides
            .keys()
            .any(|k| k.eq_ignore_ascii_case("viewBox"))
        && let (Some(w), Some(h)) = (
            attr_overrides
                .get("width")
                .map(String::as_str)
                .or_else(|| node.attribute("width"))
                .and_then(parse_px_attr),
            attr_overrides
                .get("height")
                .map(String::as_str)
                .or_else(|| node.attribute("height"))
                .and_then(parse_px_attr),
        ) {
            let vb = format!("0 0 {} {}", fmt_viewbox_num(w), fmt_viewbox_num(h));
            push_attr(out, "viewBox", &vb);
            written_attrs.push("viewBox".to_owned());
        }

    let transform_overridden = has_animated_transform;
    let css_inline_overrides: Vec<(&str, &str)> =
        if !css.static_css_props.is_empty() || keep_xml_dash_attrs {
            let mut list: Vec<(&str, &str)> = attr_overrides
                .iter()
                .filter(|(k, _)| {
                    (is_css_presentation_prop(k)
                        && css.static_css_props.contains(&k.to_ascii_lowercase()))
                        || (keep_xml_dash_attrs
                            && (k.eq_ignore_ascii_case("stroke-dasharray")
                                || k.eq_ignore_ascii_case("stroke-dashoffset")))
                })
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            list.sort_by_key(|(k, _)| *k);
            list
        } else {
            Vec::new()
        };

    let mut wrote_style_attr = false;
    for attr in node.attributes() {
        let name = attr.name();
        let qualified = match attr.namespace() {
            Some(ns) => {
                if let Some(prefix) = node.lookup_prefix(ns) {
                    format!("{prefix}:{name}")
                } else if ns == "http://www.w3.org/1999/xlink" {
                    format!("xlink:{name}")
                } else if ns == "http://www.w3.org/XML/1998/namespace" {
                    format!("xml:{name}")
                } else {
                    name.to_owned()
                }
            }
            None => name.to_owned(),
        };
        if path_length_scale.is_some() && qualified == "pathLength" {
            written_attrs.push(qualified);
            continue;
        }
        if baked_smil_origin
            && (qualified == "transform-origin" || qualified == "transform-box")
        {
            written_attrs.push(qualified);
            continue;
        }
        if qualified == "style" {
            let mut cleaned =
                strip_inline_animation_style(attr.value(), &attr_overrides, transform_overridden);
            if path_length_scale.is_some() || replace_inline_da || replace_inline_do {
                cleaned = rewrite_inline_style_dashes(
                    &cleaned,
                    path_length_scale,
                    replace_inline_da,
                    replace_inline_do,
                );
            }
            if !pl_dep_styles.is_empty() {
                let prefix = pl_dep_styles.join(";");
                if cleaned.is_empty() {
                    cleaned = prefix;
                } else {
                    cleaned = format!("{prefix};{cleaned}");
                }
            }
            for &(prop, val) in &css_inline_overrides {
                if !cleaned.is_empty() {
                    cleaned.push(';');
                }
                cleaned.push_str(prop);
                cleaned.push(':');
                cleaned.push_str(val);
            }
            for (prop, val) in &injected_dash_styles {
                if !cleaned.is_empty() {
                    cleaned.push(';');
                }
                cleaned.push_str(prop);
                cleaned.push(':');
                cleaned.push_str(val);
            }
            if let Some(ref tf_ov) = inline_transform_override {
                if !cleaned.is_empty() {
                    cleaned.push(';');
                }
                cleaned.push_str(tf_ov);
            }
            if css.has_style_attr_selector {
                cleaned = compensate_newly_activated_style_rules(
                    node,
                    css,
                    &attr_overrides,
                    emitted_styles,
                    &cleaned,
                );
            }
            if !cleaned.is_empty() {
                push_attr(out, "style", &cleaned);
            }
            wrote_style_attr = true;
            written_attrs.push(qualified);
            continue;
        }
        if ((is_root && root_wrapper_transform.is_some()) || clear_transform)
            && qualified == transform_attr_name
        {
            written_attrs.push(qualified);
            continue;
        }
        let keep_as_xml = keep_xml_dash_attrs
            && (qualified.eq_ignore_ascii_case("stroke-dasharray")
                || qualified.eq_ignore_ascii_case("stroke-dashoffset"));
        if !keep_as_xml
            && let Some(override_val) = attr_overrides.get(&qualified)
        {
            push_attr(out, &qualified, override_val);
            written_attrs.push(qualified);
            continue;
        }
        if !keep_xml_dash_attrs
            && let Some(scale) = path_length_scale
        {
            if qualified.eq_ignore_ascii_case("stroke-dasharray")
                && let Some(scaled) = scale_dash_array_value(attr.value(), scale)
            {
                push_attr(out, &qualified, &scaled);
                written_attrs.push(qualified);
                continue;
            }
            if qualified.eq_ignore_ascii_case("stroke-dashoffset")
                && let Some(scaled) = scale_dash_offset_value(attr.value(), scale)
            {
                push_attr(out, &qualified, &scaled);
                written_attrs.push(qualified);
                continue;
            }
        }
        push_attr(out, &qualified, attr.value());
        written_attrs.push(qualified);
    }

    if !wrote_style_attr
        && (!pl_dep_styles.is_empty()
            || !css_inline_overrides.is_empty()
            || !injected_dash_styles.is_empty()
            || inline_transform_override.is_some()
            || (css.has_style_attr_selector && !emitted_styles.is_empty()))
    {
        let mut style_parts: Vec<String> = pl_dep_styles;
        for (k, v) in &css_inline_overrides {
            style_parts.push(format!("{k}:{v}"));
        }
        for (k, v) in &injected_dash_styles {
            style_parts.push(format!("{k}:{v}"));
        }
        if let Some(tf_ov) = inline_transform_override {
            style_parts.push(tf_ov);
        }
        let mut style_str = style_parts.join(";");
        if css.has_style_attr_selector {
            style_str = compensate_newly_activated_style_rules(
                node,
                css,
                &attr_overrides,
                emitted_styles,
                &style_str,
            );
        }
        if !style_str.is_empty() {
            push_attr(out, "style", &style_str);
        }
    }

    let mut extra_keys: Vec<&String> = attr_overrides
        .keys()
        .filter(|k| {
            !written_attrs.iter().any(|w| w == *k)
                && !(keep_xml_dash_attrs
                    && (k.eq_ignore_ascii_case("stroke-dasharray")
                        || k.eq_ignore_ascii_case("stroke-dashoffset")))
        })
        .collect();
    extra_keys.sort();
    for key in extra_keys {
        if let Some((prefix, local)) = key.split_once(':')
            && !prefix.is_empty()
            && !prefix.eq_ignore_ascii_case("xml")
            && node.lookup_namespace_uri(Some(prefix)).is_none()
            && let Some(uri) = smil_targets.get(&node.id()).and_then(|tracks| {
                tracks
                    .iter()
                    .find_map(|&(_, child)| child.lookup_namespace_uri(Some(prefix)))
            })
        {
            if uri == "http://www.w3.org/1999/xlink" && local == "href" {
                if !written_attrs.iter().any(|w| w == "href") {
                    push_attr(out, "href", &attr_overrides[key]);
                    written_attrs.push("href".to_owned());
                }
                continue;
            }
            if let Some(target_prefix) = node.lookup_prefix(uri) {
                let emit_name = if target_prefix.is_empty() {
                    local.to_owned()
                } else {
                    format!("{target_prefix}:{local}")
                };
                if !written_attrs.iter().any(|w| w == &emit_name) {
                    push_attr(out, &emit_name, &attr_overrides[key]);
                    written_attrs.push(emit_name);
                }
                continue;
            }
            let ns_decl = format!("xmlns:{prefix}");
            if !written_attrs.iter().any(|w| w == &ns_decl) {
                push_attr(out, &ns_decl, uri);
                written_attrs.push(ns_decl);
            }
        }
        if !written_attrs.iter().any(|w| w == key) {
            push_attr(out, key, &attr_overrides[key]);
            written_attrs.push(key.to_owned());
        }
    }

    let keep_ws = preserves_whitespace_text(node);
    let has_renderable_child = node.children().any(|c| {
        if c.is_element() {
            !(is_svg_ns_element(c) && ANIMATION_TAGS.contains(&c.tag_name().name()))
        } else {
            c.is_text()
                && c.text()
                    .is_some_and(|t| if keep_ws { !t.is_empty() } else { !t.trim().is_empty() })
        }
    });

    if !has_renderable_child {
        out.push_str("/>");
        return None;
    }

    Some(WriteElemOpenState {
        next_inherited_dash,
        next_inherited_stroke,
        root_wrapper_transform,
        node_reliable_vb,
        keep_ws,
    })
}

struct SmilTransformContrib {
    #[allow(dead_code)]
    is_active: bool,
    started_at: SmilTime,
    doc_order: usize,
    additive_sum: bool,
    /// When `Some(eased_t)`, this is a SMIL `to`-only animation that interpolates from the
    /// current underlying sandwich value to `self.value` at progress `eased_t`.
    to_only_progress: Option<f32>,
    value: String,
}

fn preserves_whitespace_text(node: Node<'_, '_>) -> bool {
    if matches!(node.tag_name().name(), "text" | "tspan" | "textPath") {
        return true;
    }
    for anc in node.ancestors() {
        if !anc.is_element() {
            continue;
        }
        if let Some(sp) = anc
            .attribute((roxmltree::NS_XML_URI, "space"))
            .or_else(|| anc.attribute("xml:space"))
        {
            return sp.trim().eq_ignore_ascii_case("preserve");
        }
    }
    false
}

fn smil_attr_ref_box(node: Node<'_, '_>, view_box: [f32; 4]) -> [f32; 4] {
    let tag = node.tag_name().name();
    let is_obb_server = (matches!(tag, "linearGradient" | "radialGradient")
        && !node
            .attribute("gradientUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")))
        || (tag == "pattern"
            && !node
                .attribute("patternUnits")
                .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")))
        || (tag == "mask"
            && !node
                .attribute("maskUnits")
                .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")));
    if is_obb_server {
        [0.0, 0.0, 1.0, 1.0]
    } else {
        view_box
    }
}

fn smil_percent_ref_span(attr: &str, view_box: [f32; 4]) -> Option<f32> {
    match attr {
        "x" | "width" | "cx" | "fx" | "rx" | "x1" | "x2" => Some(view_box[2]),
        "y" | "height" | "cy" | "fy" | "ry" | "y1" | "y2" => Some(view_box[3]),
        "r" | "fr" | "stroke-width" | "stroke-dashoffset" => {
            Some(view_box[2].d_hypot(view_box[3]) / std::f32::consts::SQRT_2)
        }
        _ => None,
    }
}

fn add_smil_attr_value(attr: &str, base: &str, delta: &str, view_box: [f32; 4]) -> String {
    let base = base.trim();
    let delta = delta.trim();
    if let (Some(na), Some(nb)) = (parse_pure_numbers(base), parse_pure_numbers(delta))
        && na.len() == nb.len()
        && !na.is_empty()
    {
        let mut out = String::new();
        for (i, (va, vb)) in na.iter().zip(nb.iter()).enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{}", fmt_num(va + vb));
        }
        return out;
    }
    if let (Some((va, ua)), Some((vb, ub))) = (parse_num_opt_unit(base), parse_num_opt_unit(delta)) {
        if ua.eq_ignore_ascii_case(ub) {
            return format!("{}{}", fmt_num(va + vb), ua);
        }
        if let (Some(pa), Some(pb)) = (parse_css_abs_length_px(base), parse_css_abs_length_px(delta))
        {
            return fmt_num(pa + pb);
        }
        if let Some(span) = smil_percent_ref_span(attr, view_box) {
            let resolve = |raw: &str, v: f32, u: &str| -> Option<f32> {
                if u == "%" {
                    Some(v / 100.0 * span)
                } else {
                    parse_css_abs_length_px(raw)
                }
            };
            if let (Some(pa), Some(pb)) = (resolve(base, va, ua), resolve(delta, vb, ub)) {
                return fmt_num(pa + pb);
            }
        }
        if ua.is_empty() && va.abs() < 1e-6 {
            return format!("{}{}", fmt_num(vb), ub);
        }
        if ub.is_empty() && vb.abs() < 1e-6 {
            return format!("{}{}", fmt_num(va), ua);
        }
    }
    if let (Ok(ca), Ok(cb)) = (
        base.parse::<svgtypes::Color>(),
        delta.parse::<svgtypes::Color>(),
    ) {
        let r = ca.red.saturating_add(cb.red);
        let g = ca.green.saturating_add(cb.green);
        let b = ca.blue.saturating_add(cb.blue);
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    delta.to_owned()
}

fn add_smil_transform_value(tf_type: &str, base: &str, delta: &str) -> String {
    let na = parse_number_list(base);
    let nb = parse_number_list(delta);
    let lower = tf_type.to_ascii_lowercase();
    if lower == "translate" && !na.is_empty() && !nb.is_empty() {
        let ax = na[0];
        let ay = na.get(1).copied().unwrap_or(0.0);
        let bx = nb[0];
        let by = nb.get(1).copied().unwrap_or(0.0);
        return format!("{} {}", fmt_num(ax + bx), fmt_num(ay + by));
    }
    if lower == "scale" && !na.is_empty() && !nb.is_empty() {
        let ax = na[0];
        let ay = na.get(1).copied().unwrap_or(ax);
        let bx = nb[0];
        let by = nb.get(1).copied().unwrap_or(bx);
        return format!("{} {}", fmt_num(ax + bx), fmt_num(ay + by));
    }
    if lower == "rotate" && !na.is_empty() && !nb.is_empty() {
        let aa = na[0];
        let ba = nb[0];
        if na.len() >= 3 || nb.len() >= 3 {
            let acx = na.get(1).copied().unwrap_or(0.0);
            let acy = na.get(2).copied().unwrap_or(0.0);
            let bcx = nb.get(1).copied().unwrap_or(0.0);
            let bcy = nb.get(2).copied().unwrap_or(0.0);
            return format!(
                "{} {} {}",
                fmt_num(aa + ba),
                fmt_num(acx + bcx),
                fmt_num(acy + bcy)
            );
        }
        return fmt_num(aa + ba);
    }
    add_smil_attr_value("transform", base, delta, [0.0, 0.0, 100.0, 100.0])
}

fn scale_smil_value_for_accumulate(
    track: &SmilTrack,
    end_val: &str,
    cycle_idx: u64,
) -> Option<String> {
    if cycle_idx == 0 {
        return None;
    }
    let k = cycle_idx as f32;
    let end_val = end_val.trim();
    if let Some(nums) = parse_pure_numbers(end_val)
        && !nums.is_empty()
    {
        let mut out = String::new();
        for (i, v) in nums.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{}", fmt_num(*v * k));
        }
        return Some(out);
    }
    if let Some((v, unit)) = parse_num_opt_unit(end_val) {
        return Some(format!("{}{}", fmt_num(v * k), unit));
    }
    if track.transform_type.is_none()
        && let Ok(c) = end_val.parse::<svgtypes::Color>()
    {
        let mul_u8 = |ch: u8| -> u8 { ((u64::from(ch)).saturating_mul(cycle_idx)).min(255) as u8 };
        return Some(format!("#{:02x}{:02x}{:02x}", mul_u8(c.red), mul_u8(c.green), mul_u8(c.blue)));
    }
    None
}

fn resolve_smil_attr_contribs(
    attr: &str,
    contribs: &mut [SmilTransformContrib],
    view_box: [f32; 4],
    base_fn: impl FnOnce() -> String,
) -> String {
    // Per SMIL 3.0 §3.6, sandwich priority is determined by most recent begin time, then
    // document order; frozen intervals retain their begin-time priority over earlier active ones.
    contribs.sort_by_key(|c| (c.started_at, c.doc_order));
    let (mut cur, tail) = if let Some(rep_idx) = contribs
        .iter()
        .rposition(|c| !c.additive_sum && c.to_only_progress.is_none())
    {
        (contribs[rep_idx].value.clone(), &contribs[rep_idx + 1..])
    } else {
        (base_fn(), &contribs[..])
    };
    for c in tail {
        if let Some(t) = c.to_only_progress {
            cur = if attr == "d" {
                interpolate_path_d(&cur, &c.value, t)
            } else {
                interpolate_value(&cur, &c.value, t)
            };
        } else {
            cur = add_smil_attr_value(attr, &cur, &c.value, view_box);
        }
    }
    cur
}

/// Resolves SMIL transform contributions per the SMIL 3.0 animation sandwich model:
/// orders entries from lowest to highest priority `(started_at, doc_order)`,
/// then applies the highest-priority replace entry (clearing any lower-priority additive
/// entries) followed by all higher-priority additive entries.
fn resolve_smil_transforms(
    contribs: &mut [SmilTransformContrib],
    base_transform: Option<&str>,
) -> (Option<String>, Vec<String>) {
    if contribs.is_empty() {
        return (None, Vec::new());
    }
    contribs.sort_by_key(|c| (c.started_at, c.doc_order));
    let (mut replaced, tail) = if let Some(rep_idx) = contribs
        .iter()
        .rposition(|c| !c.additive_sum && c.to_only_progress.is_none())
    {
        (Some(contribs[rep_idx].value.clone()), &contribs[rep_idx + 1..])
    } else {
        (None, &contribs[..])
    };
    let mut extra: Vec<String> = Vec::new();
    for c in tail {
        if let Some(t) = c.to_only_progress {
            let under_folded =
                fold_underlying_smil_transform(replaced.as_deref().or(base_transform), &extra, &c.value);
            let interp = interpolate_smil_to_transform(under_folded.as_deref(), &c.value, t);
            replaced = Some(interp);
            extra.clear();
        } else {
            extra.push(c.value.clone());
        }
    }
    (replaced, extra)
}

fn fold_underlying_smil_transform(
    base_or_rep: Option<&str>,
    extra: &[String],
    target: &str,
) -> Option<String> {
    let (t_kind, _) = split_single_svg_transform(target)?;
    let mut parts: Vec<&str> = Vec::new();
    if let Some(b) = base_or_rep {
        let trimmed = b.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    for e in extra {
        let trimmed = e.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return Some(parts[0].to_owned());
    }
    // Fold a chain of same-kind SMIL transforms (e.g. base/additive translate or scale)
    // into a single combined transform so `to`-only animation interpolates from the real underlying value.
    if t_kind.eq_ignore_ascii_case("translate") {
        let mut sx = 0.0_f32;
        let mut sy = 0.0_f32;
        for p in &parts {
            let (k, nums) = split_single_svg_transform(p)?;
            if !k.eq_ignore_ascii_case("translate") || nums.is_empty() {
                return None;
            }
            sx += nums[0];
            sy += nums.get(1).copied().unwrap_or(0.0);
        }
        return Some(format!("translate({} {})", fmt_num(sx), fmt_num(sy)));
    }
    if t_kind.eq_ignore_ascii_case("scale") {
        let mut sx = 1.0_f32;
        let mut sy = 1.0_f32;
        for p in &parts {
            let (k, nums) = split_single_svg_transform(p)?;
            if !k.eq_ignore_ascii_case("scale") || nums.is_empty() {
                return None;
            }
            sx *= nums[0];
            sy *= nums.get(1).copied().unwrap_or(nums[0]);
        }
        return Some(format!("scale({} {})", fmt_num(sx), fmt_num(sy)));
    }
    if t_kind.eq_ignore_ascii_case("rotate") {
        let mut ang = 0.0_f32;
        let mut center: Option<(f32, f32)> = None;
        for p in &parts {
            let (k, nums) = split_single_svg_transform(p)?;
            if !k.eq_ignore_ascii_case("rotate") || nums.is_empty() {
                return None;
            }
            let c = if nums.len() >= 3 {
                (nums[1], nums[2])
            } else {
                (0.0, 0.0)
            };
            if let Some(prev) = center
                && ((prev.0 - c.0).abs() > 1e-4 || (prev.1 - c.1).abs() > 1e-4)
            {
                return None;
            }
            center = Some(c);
            ang += nums[0];
        }
        let (cx, cy) = center.unwrap_or((0.0, 0.0));
        if cx.abs() < 1e-4 && cy.abs() < 1e-4 {
            return Some(format!("rotate({})", fmt_num(ang)));
        }
        return Some(format!("rotate({} {} {})", fmt_num(ang), fmt_num(cx), fmt_num(cy)));
    }
    None
}

fn split_single_svg_transform(s: &str) -> Option<(&str, Vec<f32>)> {
    let trimmed = s.trim();
    let open = trimmed.find('(')?;
    let close = trimmed.rfind(')')?;
    if close + 1 != trimmed.len() || trimmed[..open].contains(')') {
        return None;
    }
    let kind = trimmed[..open].trim();
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let nums = parse_number_list(&trimmed[open + 1..close]);
    Some((kind, nums))
}

fn interpolate_smil_to_transform(under: Option<&str>, target: &str, t: f32) -> String {
    let Some((t_kind, t_nums)) = split_single_svg_transform(target) else {
        return if t < 0.5 {
            under.unwrap_or("").to_owned()
        } else {
            target.to_owned()
        };
    };
    let mut a_nums = if let Some(u) = under
        && let Some((u_kind, u_nums)) = split_single_svg_transform(u)
        && u_kind.eq_ignore_ascii_case(t_kind)
    {
        u_nums
    } else if t_kind.eq_ignore_ascii_case("scale") {
        vec![1.0; t_nums.len().max(1)]
    } else if t_kind.eq_ignore_ascii_case("rotate") && t_nums.len() == 3 {
        vec![0.0, t_nums[1], t_nums[2]]
    } else {
        vec![0.0; t_nums.len().max(1)]
    };
    let mut b_nums = t_nums;
    if t_kind.eq_ignore_ascii_case("translate") {
        if a_nums.len() == 1 && b_nums.len() == 2 {
            a_nums.push(0.0);
        } else if b_nums.len() == 1 && a_nums.len() == 2 {
            b_nums.push(0.0);
        }
    } else if t_kind.eq_ignore_ascii_case("scale") {
        if a_nums.len() == 1 && b_nums.len() == 2 {
            a_nums.push(a_nums[0]);
        } else if b_nums.len() == 1 && a_nums.len() == 2 {
            b_nums.push(b_nums[0]);
        }
    } else if t_kind.eq_ignore_ascii_case("rotate") {
        // Preserve the actual `(0, 0)` pivot of a 1-arg `rotate(angle)` instead of jumping
        // immediately to the 3-arg target's `(cx, cy)` at `t = 0`.
        if a_nums.len() == 1 && b_nums.len() == 3 {
            a_nums.push(0.0);
            a_nums.push(0.0);
        } else if b_nums.len() == 1 && a_nums.len() == 3 {
            b_nums.push(0.0);
            b_nums.push(0.0);
        }
    }
    if a_nums.len() != b_nums.len() || a_nums.is_empty() {
        return if t < 0.5 {
            under.unwrap_or("").to_owned()
        } else {
            target.to_owned()
        };
    }
    let mut args = String::new();
    for (i, (&va, &vb)) in a_nums.iter().zip(b_nums.iter()).enumerate() {
        if i > 0 {
            args.push(' ');
        }
        args.push_str(&fmt_num(va + (vb - va) * t));
    }
    format!("{t_kind}({args})")
}

fn push_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn escape_xml_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn compose_transforms(
    base: Option<String>,
    replaced: Option<String>,
    extra: &[String],
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(rep) = replaced {
        if !rep.trim().is_empty() {
            parts.push(rep);
        }
    } else if let Some(b) = base
        && !b.trim().is_empty() {
            parts.push(b);
        }
    for e in extra {
        if !e.trim().is_empty() {
            parts.push(e.clone());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

// --- SMIL parsing & evaluation ----------------------------------------------

/// Resolves exact `(simple_dur, base_active_dur)` in `SmilTime` for a SMIL animation element
/// honoring `dur`, `repeatCount`, and `repeatDur`.
fn smil_base_durations(node: Node<'_, '_>) -> (SmilTime, SmilTime) {
    let raw_rc = node
        .attribute("repeatCount")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_rd = node
        .attribute("repeatDur")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let apply_repeat = |simple_dur: SmilTime| -> SmilTime {
        let parsed_rd: Option<Option<SmilTime>> = raw_rd.and_then(|rd_str| {
            if rd_str.eq_ignore_ascii_case("indefinite") {
                Some(None)
            } else {
                SmilTime::parse_finite_clock(rd_str)
                    .filter(|d| d.is_positive())
                    .map(Some)
            }
        });
        let rc_dur = match raw_rc {
            Some(v) if v.eq_ignore_ascii_case("indefinite") => SmilTime::Indefinite,
            Some(v) => simple_dur.mul_positive_decimal(v).unwrap_or(simple_dur),
            None if parsed_rd.is_some() => SmilTime::Indefinite,
            None => simple_dur,
        };
        match parsed_rd {
            Some(Some(rd_dur)) if simple_dur.is_positive() => rc_dur.min(rd_dur),
            _ => rc_dur,
        }
    };

    if node.tag_name().name() == "set" {
        let dur_opt = node
            .attribute("dur")
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("indefinite"))
            .and_then(|s| SmilTime::parse_finite_clock(s).filter(|d| d.is_positive()));
        if let Some(d) = dur_opt {
            return (d, apply_repeat(d));
        }
        let rd_opt = raw_rd
            .filter(|s| !s.eq_ignore_ascii_case("indefinite"))
            .and_then(|rd| SmilTime::parse_finite_clock(rd).filter(|d| d.is_positive()));
        return match rd_opt {
            Some(rd) => (rd, rd),
            None => (SmilTime::ONE_SEC, SmilTime::Indefinite),
        };
    }

    let raw_dur = node.attribute("dur").map(str::trim);
    if raw_dur.is_none() || raw_dur.is_some_and(|s| s.eq_ignore_ascii_case("indefinite")) {
        let rd_opt = raw_rd
            .filter(|s| !s.eq_ignore_ascii_case("indefinite"))
            .and_then(|rd| SmilTime::parse_finite_clock(rd).filter(|d| d.is_positive()));
        return (SmilTime::Indefinite, rd_opt.unwrap_or(SmilTime::Indefinite));
    }
    let dur = raw_dur
        .and_then(SmilTime::parse_finite_clock)
        .unwrap_or(SmilTime::ZERO)
        .non_negative();
    (dur, apply_repeat(dur))
}

fn canonical_smil_attr_key(
    node: Node<'_, '_>,
    anim: Node<'_, '_>,
    raw_attr: &str,
) -> Option<String> {
    let Some((prefix, local)) = raw_attr.split_once(':') else {
        return Some(raw_attr.to_owned());
    };
    if prefix.is_empty() || local.is_empty() || local.contains(':') {
        return None;
    }
    if prefix.eq_ignore_ascii_case("xml") {
        return Some(raw_attr.to_owned());
    }
    let uri = anim
        .lookup_namespace_uri(Some(prefix))
        .or_else(|| node.lookup_namespace_uri(Some(prefix)))?;
    if let Some(existing) = node
        .attributes()
        .find(|a| a.name() == local && a.namespace() == Some(uri))
    {
        if let Some(p) = node.lookup_prefix(uri)
            && !p.is_empty()
        {
            return Some(format!("{p}:{}", existing.name()));
        }
        return Some(existing.name().to_owned());
    }
    if let Some(p) = node.lookup_prefix(uri) {
        return Some(if p.is_empty() {
            local.to_owned()
        } else {
            format!("{p}:{local}")
        });
    }
    Some(raw_attr.to_owned())
}

fn parse_smil_min_max(node: Node<'_, '_>) -> (Option<SmilTime>, Option<SmilTime>) {
    let parse_one = |attr: &str| -> Option<SmilTime> {
        let raw = node.attribute(attr)?.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("media") {
            return None;
        }
        if raw.eq_ignore_ascii_case("indefinite") {
            return (attr == "max").then_some(SmilTime::Indefinite);
        }
        SmilTime::parse_finite_clock(raw).filter(|t| t.is_positive())
    };
    let min_dur = parse_one("min");
    let max_dur = parse_one("max");
    if let (Some(mn), Some(mx)) = (min_dur, max_dur)
        && mx < mn
    {
        return (None, None);
    }
    (min_dur, max_dur)
}

fn smil_node_active_dur(
    node: Node<'_, '_>,
    begin: SmilTime,
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
) -> SmilTime {
    let (_, base_dur) = smil_base_durations(node);
    let mut active_dur = base_dur;
    if let Some(end_raw) = node.attribute("end").map(str::trim).filter(|s| !s.is_empty()) {
        let ends = parse_begin_all(Some(end_raw), id_timings);
        if let Some(end_t) = ends
            .into_iter()
            .map(|eb| eb.time)
            .find(|&e| e.is_finite() && e >= begin)
            && let Some(clamp_dur) = end_t.sub_finite(begin)
        {
            active_dur = active_dur.min(clamp_dur.non_negative());
        }
    }
    let (min_dur, max_dur) = parse_smil_min_max(node);
    if let Some(mx) = max_dur
        && active_dur > mx
    {
        active_dur = mx;
    }
    if let Some(mn) = min_dur
        && active_dur < mn
    {
        active_dur = mn;
    }
    active_dur
}

fn parse_end_times(
    raw: &str,
    begins: &[SmilBegin],
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
    cyclic_id_periods: Option<&HashMap<String, Vec<SmilTime>>>,
) -> (Vec<SmilTime>, bool) {
    let mut ends: Vec<SmilTime> = Vec::new();
    let mut may_be_open = false;
    for tok in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if tok.eq_ignore_ascii_case("indefinite") {
            may_be_open = true;
            continue;
        }
        let mut base = Vec::new();
        parse_begin_token_all(tok, id_timings, &mut base);
        if base.is_empty() {
            may_be_open = true;
        }
        for eb in &base {
            ends.push(eb.time);
        }
        if let Some(cperiods) = cyclic_id_periods
            && let Some(ref_id) = extract_syncbase_id(tok)
            && let Some(periods) = cperiods.get(ref_id)
        {
            for eb in &base {
                if !eb.time.is_finite() || !eb.is_cyclic {
                    continue;
                }
                for &period in periods {
                    if !period.is_finite() || !period.is_positive() {
                        continue;
                    }
                    for sb in begins {
                        if !sb.time.is_finite() || eb.time > sb.time {
                            continue;
                        }
                        if eb.time == sb.time {
                            ends.push(eb.time.add(period));
                        } else if let Some(delta) = sb.time.sub_finite(eb.time)
                            && let Some(k) = delta.ceil_div_positive(period)
                        {
                            let cand = eb.time.add(period.mul_i128(k));
                            ends.push(cand);
                            if cand == sb.time {
                                ends.push(cand.add(period));
                            }
                        }
                    }
                }
            }
        }
    }
    ends.sort();
    ends.dedup();
    (ends, may_be_open)
}

fn compute_smil_intervals(
    node: Node<'_, '_>,
    begins: &[SmilBegin],
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
    cyclic_id_periods: Option<&HashMap<String, Vec<SmilTime>>>,
) -> Vec<SmilInterval> {
    if begins.is_empty() {
        return Vec::new();
    }
    let (simple_dur, base_active_dur) = smil_base_durations(node);

    let explicit_ends: Option<(Vec<SmilTime>, bool)> = node
        .attribute("end")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| parse_end_times(raw, begins, id_timings, cyclic_id_periods));

    let (min_dur, max_dur) = parse_smil_min_max(node);

    let restart = node.attribute("restart").map(str::trim).unwrap_or("always");
    let mut intervals: Vec<SmilInterval> = Vec::with_capacity(begins.len());
    let mut last_explicit_end: Option<SmilTime> = None;
    for &sb in begins {
        let b = sb.time;
        let mut active_dur = base_active_dur;
        let mut used_explicit_end: Option<SmilTime> = None;
        if let Some((ref ends, may_be_open)) = explicit_ends {
            // Per SMIL 3.0 §5.4.3, an explicit end instance that ended the immediately preceding
            // interval at `b` is not reused to terminate a new interval starting at `b`.
            let strict_gt =
                intervals.last().is_some_and(|prev| prev.end == b) && last_explicit_end == Some(b);
            if let Some(end_t) = ends
                .iter()
                .copied()
                .find(|&e| e.is_finite() && if strict_gt { e > b } else { e >= b })
            {
                if let Some(clamp_dur) = end_t.sub_finite(b) {
                    let clamp_dur = clamp_dur.non_negative();
                    if clamp_dur <= active_dur {
                        active_dur = clamp_dur;
                        used_explicit_end = Some(end_t);
                    }
                }
            } else if !may_be_open {
                // Per SMIL 3.0 §5.4.3, when an explicit finite `end` list has no remaining
                // end instance >= begin (and no `indefinite`/open condition), no interval begins.
                continue;
            }
        }
        if let Some(mx) = max_dur
            && active_dur > mx
        {
            active_dur = mx;
        }
        if let Some(mn) = min_dur
            && active_dur < mn
        {
            active_dur = mn;
        }
        let end = b.add(active_dur);
        let iv = SmilInterval {
            begin: b,
            strict_after: sb.strict_after,
            end,
            active_dur,
            simple_dur,
            is_cyclic: sb.is_cyclic,
        };
        if restart.eq_ignore_ascii_case("never") {
            if intervals.is_empty() {
                intervals.push(iv);
            }
            break;
        } else if restart.eq_ignore_ascii_case("whenNotActive") {
            if let Some(prev) = intervals.last()
                && prev.end > b
            {
                continue;
            }
            last_explicit_end = used_explicit_end.filter(|&e| e == end);
            intervals.push(iv);
        } else {
            // Default `restart="always"`: a new begin instance truncates any still-active prior interval.
            if let Some(prev) = intervals.last_mut()
                && prev.end > b
            {
                prev.end = b;
                prev.active_dur = b
                    .sub_finite(prev.begin)
                    .unwrap_or(SmilTime::ZERO)
                    .non_negative();
            }
            last_explicit_end = used_explicit_end.filter(|&e| e == end);
            intervals.push(iv);
        }
    }
    intervals
}

fn collect_smil_schedule(doc: &Document<'_>) -> SmilSchedule {
    let mut map: HashMap<String, Vec<SmilIdEntry>> = HashMap::new();
    let anim_nodes: Vec<Node<'_, '_>> = doc
        .descendants()
        .filter(|n| {
            n.is_element()
                && is_svg_ns_element(*n)
                && matches!(
                    n.tag_name().name(),
                    "animate" | "animateColor" | "animateTransform" | "animateMotion" | "set"
                )
        })
        .collect();

    // Map each SMIL `id` to its NodeId and collect `begin` dependency edges (`src_id -> dependent_node`).
    let mut id_to_node: HashMap<String, NodeId> = HashMap::new();
    let mut dependents: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for &node in &anim_nodes {
        if let Some(id) = node.attribute("id") {
            id_to_node.insert(id.to_owned(), node.id());
        }
    }
    for &node in &anim_nodes {
        let Some(raw_begin) = node.attribute("begin") else {
            continue;
        };
        for tok in raw_begin.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(ref_id) = extract_syncbase_id(tok)
                && let Some(&src_node) = id_to_node.get(ref_id) {
                    dependents.entry(src_node).or_default().push(node.id());
                }
        }
    }

    let restart_never_nodes: HashSet<NodeId> = anim_nodes
        .iter()
        .filter(|&&n| {
            n.attribute("restart")
                .is_some_and(|r| r.trim().eq_ignore_ascii_case("never"))
        })
        .map(|n| n.id())
        .collect();

    // Pre-compute whether `target_node` is reachable from `start_node` through `dependents`
    // without traversing `restart="never"` nodes (which fire at most once and break cycles).
    // Uses the exact same reachability condition as cyclic period detection below.
    let reaches = |start_node: NodeId, target_node: NodeId| -> bool {
        if restart_never_nodes.contains(&start_node) || restart_never_nodes.contains(&target_node) {
            return false;
        }
        let mut visited: HashSet<NodeId> = HashSet::new();
        let mut queue: Vec<NodeId> = vec![start_node];
        visited.insert(start_node);
        while let Some(cur) = queue.pop() {
            if cur == target_node {
                return true;
            }
            if let Some(nexts) = dependents.get(&cur) {
                for &nxt in nexts {
                    if !restart_never_nodes.contains(&nxt) && visited.insert(nxt) {
                        queue.push(nxt);
                    }
                }
            }
        }
        false
    };

    // Iterate until convergence so long id.begin / id.end chains (e.g. 12-dot spinners)
    // and multi-begin schedules (`begin="0s;2s"`) resolve completely.
    let max_passes = (anim_nodes.len() + 2).min(512);
    for _ in 0..max_passes {
        let mut changed = false;
        for &node in &anim_nodes {
            let Some(id) = node.attribute("id") else {
                continue;
            };
            let raw_begin = node.attribute("begin").map(str::trim).filter(|s| !s.is_empty());
            let begins: Vec<SmilBegin> = if let Some(rb) = raw_begin {
                let mut list = Vec::new();
                let toks: Vec<&str> = rb
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let has_non_cyclic_seed = toks.iter().any(|&tok| {
                    !extract_syncbase_id(tok)
                        .and_then(|ref_id| id_to_node.get(ref_id).copied())
                        .is_some_and(|src_node| reaches(node.id(), src_node))
                });
                for tok in toks {
                    if has_non_cyclic_seed
                        && let Some(ref_id) = extract_syncbase_id(tok)
                        && let Some(&src_node) = id_to_node.get(ref_id)
                        && reaches(node.id(), src_node)
                    {
                        // Cyclic back-edge on a cycle head (at any position in `begin`):
                        // handled by `node_cycle_periods`.
                        continue;
                    }
                    parse_begin_token_all(tok, &map, &mut list);
                }
                sort_and_dedup_smil_begins(&mut list);
                list.truncate(MAX_SMIL_INSTANCES);
                if list.is_empty() {
                    if map.remove(id).is_some() {
                        changed = true;
                    }
                    continue;
                }
                list
            } else {
                vec![SmilBegin {
                    time: SmilTime::ZERO,
                    strict_after: None,
                    is_cyclic: false,
                }]
            };
            let entries: Vec<SmilIdEntry> = compute_smil_intervals(node, &begins, &map, None)
                .into_iter()
                .map(|iv| SmilIdEntry {
                    begin: iv.begin,
                    begin_strict_after: iv.strict_after,
                    end: iv.end,
                    has_pos_dur: iv.active_dur.is_positive(),
                    is_cyclic: iv.is_cyclic,
                })
                .collect();
            let same = map.get(id).is_some_and(|prev| prev == &entries);
            if !same {
                map.insert(id.to_owned(), entries);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Identify true cyclic SMIL graphs: a node whose `begin` contains a resolved first start AND a
    // syncbase reference (`otherId.end...` / `otherId.begin...`) reachable from this node in the
    // dependency graph without crossing a `restart="never"` node.
    // If any node on the cycle SCC carries an explicit finite non-cyclic `end` list, the cycle is
    // bounded rather than infinite and is expanded to its finite intervals instead.
    let node_has_finite_end_cap = |n: Node<'_, '_>,
                                   m: &HashMap<String, Vec<SmilIdEntry>>,
                                   cyclic_nodes: Option<&HashSet<NodeId>>|
     -> bool {
        let Some(raw) = n.attribute("end").map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let has_cycle_end_ref = raw.split(';').any(|tok| {
            extract_syncbase_id(tok)
                .and_then(|rid| id_to_node.get(rid).copied())
                .is_some_and(|src| {
                    reaches(n.id(), src)
                        || cyclic_nodes.is_some_and(|set| set.contains(&src))
                })
        });
        if has_cycle_end_ref {
            return false;
        }
        let (ends, may_be_open) = parse_end_times(raw, &[], m, None);
        !may_be_open && ends.iter().any(|e| e.is_finite())
    };
    let mut node_cycle_periods: HashMap<NodeId, SmilTime> = HashMap::new();
    let mut cyclic_id_periods: HashMap<String, Vec<SmilTime>> = HashMap::new();
    let mut cycle_heads: HashSet<NodeId> = HashSet::new();
    let mut cyclic_ids: HashSet<String> = HashSet::new();
    let mut finite_cycle_heads: HashSet<NodeId> = HashSet::new();
    for &node in &anim_nodes {
        if restart_never_nodes.contains(&node.id()) {
            continue;
        }
        let Some(raw_begin) = node.attribute("begin") else {
            continue;
        };
        let parts: Vec<&str> = raw_begin
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            continue;
        }
        // Separate non-cyclic seed begins from cyclic back-edges regardless of list order.
        let mut seed_begins: Vec<SmilTime> = Vec::new();
        let mut back_edges: Vec<(&str, NodeId)> = Vec::new();
        for &part in &parts {
            if let Some(ref_id) = extract_syncbase_id(part)
                && let Some(&target_node) = id_to_node.get(ref_id)
                && reaches(node.id(), target_node)
            {
                back_edges.push((part, target_node));
            } else if let Some(sb) = parse_begin_token(part, &map) {
                seed_begins.push(sb.time);
            }
        }
        seed_begins.sort();
        let Some(&first) = seed_begins.first() else {
            continue;
        };
        let restart_when_not_active = node
            .attribute("restart")
            .is_some_and(|r| r.trim().eq_ignore_ascii_case("whenNotActive"));
        let first_end = first.add(smil_node_active_dur(node, first, &map));
        for &(later, target_node) in &back_edges {
            let Some(second_sb) = parse_begin_token(later, &map) else {
                continue;
            };
            let second = second_sb.time;
            if restart_when_not_active && first_end > second {
                continue;
            }
            let Some(period_time) = second.sub_finite(first) else {
                continue;
            };
            if !period_time.is_positive() {
                continue;
            }
            // BFS forward from `node.id()` through `dependents` (skipping `restart="never"` nodes
            // that cannot restart) to confirm `target_node` is reachable and collect cyclic members.
            let mut visited: HashSet<NodeId> = HashSet::new();
            let mut queue: Vec<NodeId> = vec![node.id()];
            visited.insert(node.id());
            while let Some(cur) = queue.pop() {
                if let Some(nexts) = dependents.get(&cur) {
                    for &nxt in nexts {
                        if !restart_never_nodes.contains(&nxt) && visited.insert(nxt) {
                            queue.push(nxt);
                        }
                    }
                }
            }
            if visited.contains(&target_node) {
                let scc: HashSet<NodeId> = visited
                    .iter()
                    .copied()
                    .filter(|&member| reaches(member, target_node))
                    .collect();
                let scc_has_finite_cap = scc.iter().any(|&member| {
                    doc.get_node(member)
                        .is_some_and(|mnode| node_has_finite_end_cap(mnode, &map, None))
                });
                if scc_has_finite_cap {
                    finite_cycle_heads.insert(node.id());
                    continue;
                }
                cycle_heads.insert(node.id());
                // Propagate cycle periods forward from the infinite SCC, adjusting for
                // `restart="whenNotActive"` along the dependency chain and stopping at any
                // downstream node with a finite explicit `end` cap so neither it nor its own
                // downstream dependents inherit an infinite cycle period.
                let effective_member_period = |member: NodeId, incoming: SmilTime| -> SmilTime {
                    let Some(mnode) = doc.get_node(member) else {
                        return incoming;
                    };
                    if !mnode
                        .attribute("restart")
                        .is_some_and(|r| r.trim().eq_ignore_ascii_case("whenNotActive"))
                    {
                        return incoming;
                    }
                    let m_begin = mnode
                        .attribute("id")
                        .and_then(|mid| map.get(mid))
                        .and_then(|v| v.first())
                        .map(|e| e.begin)
                        .or_else(|| {
                            mnode
                                .attribute("begin")
                                .and_then(|b| parse_begin_all(Some(b), &map).first().map(|sb| sb.time))
                        })
                        .unwrap_or(first);
                    let m_dur = smil_node_active_dur(mnode, m_begin, &map);
                    if m_dur.is_finite()
                        && m_dur > incoming
                        && let Some(stride) = m_dur.ceil_div_positive(incoming)
                    {
                        incoming.mul_i128(stride)
                    } else {
                        incoming
                    }
                };
                let mut prop_periods: HashMap<NodeId, SmilTime> = HashMap::new();
                let mut prop_visited: HashSet<NodeId> = scc.clone();
                let mut prop_queue: Vec<(NodeId, SmilTime)> = Vec::new();
                for &member in &scc {
                    let mp = effective_member_period(member, period_time);
                    prop_periods.insert(member, mp);
                    prop_queue.push((member, mp));
                }
                while let Some((cur, cur_period)) = prop_queue.pop() {
                    if let Some(nexts) = dependents.get(&cur) {
                        for &nxt in nexts {
                            if restart_never_nodes.contains(&nxt) || prop_visited.contains(&nxt) {
                                continue;
                            }
                            if doc.get_node(nxt).is_some_and(|mnode| {
                                node_has_finite_end_cap(mnode, &map, Some(&prop_visited))
                            }) {
                                continue;
                            }
                            let nxt_period = effective_member_period(nxt, cur_period);
                            prop_visited.insert(nxt);
                            prop_periods.insert(nxt, nxt_period);
                            prop_queue.push((nxt, nxt_period));
                        }
                    }
                }
                for (&member, &member_period) in &prop_periods {
                    if let Some(mnode) = doc.get_node(member)
                        && let Some(mid) = mnode.attribute("id")
                    {
                        cyclic_ids.insert(mid.to_owned());
                        let entry = cyclic_id_periods.entry(mid.to_owned()).or_default();
                        if !entry.contains(&member_period) && entry.len() < 16 {
                            entry.push(member_period);
                        }
                    }
                    node_cycle_periods
                        .entry(member)
                        .and_modify(|p| *p = (*p).max(member_period))
                        .or_insert(member_period);
                }
            }
        }
    }

    // Expand finite cycles terminated by an explicit `end` cap up to convergence.
    if !finite_cycle_heads.is_empty() {
        for _ in 0..MAX_SMIL_INSTANCES {
            let mut changed = false;
            for &node in &anim_nodes {
                let Some(id) = node.attribute("id") else {
                    continue;
                };
                if cycle_heads.contains(&node.id()) {
                    continue;
                }
                let raw_begin = node.attribute("begin").map(str::trim).filter(|s| !s.is_empty());
                let begins: Vec<SmilBegin> = if let Some(rb) = raw_begin {
                    let mut list = Vec::new();
                    for tok in rb.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                        parse_begin_token_all(tok, &map, &mut list);
                    }
                    sort_and_dedup_smil_begins(&mut list);
                    list.truncate(MAX_SMIL_INSTANCES);
                    if list.is_empty() {
                        if map.remove(id).is_some() {
                            changed = true;
                        }
                        continue;
                    }
                    list
                } else {
                    vec![SmilBegin {
                        time: SmilTime::ZERO,
                        strict_after: None,
                        is_cyclic: false,
                    }]
                };
                let entries: Vec<SmilIdEntry> = compute_smil_intervals(node, &begins, &map, None)
                    .into_iter()
                    .map(|iv| SmilIdEntry {
                        begin: iv.begin,
                        begin_strict_after: iv.strict_after,
                        end: iv.end,
                        has_pos_dur: iv.active_dur.is_positive(),
                        is_cyclic: iv.is_cyclic,
                    })
                    .collect();
                let same = map.get(id).is_some_and(|prev| prev == &entries);
                if !same {
                    map.insert(id.to_owned(), entries);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Re-converge `id_timings` with discovered cyclic periods and per-instance `is_cyclic`
    // flags so downstream `end="cycleId.begin"` / `begin="cycleId.begin"` expand only cyclic
    // occurrences and leave one-shot non-cyclic instances non-periodic.
    if !cyclic_id_periods.is_empty() {
        for _ in 0..max_passes {
            let mut changed = false;
            for &node in &anim_nodes {
                let Some(id) = node.attribute("id") else {
                    continue;
                };
                let is_head = cycle_heads.contains(&node.id());
                let raw_begin = node.attribute("begin").map(str::trim).filter(|s| !s.is_empty());
                let mut begins: Vec<SmilBegin> = if let Some(rb) = raw_begin {
                    let mut list = Vec::new();
                    let toks: Vec<&str> = rb
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    let has_non_cyclic_seed = toks.iter().any(|&tok| {
                        !extract_syncbase_id(tok)
                            .and_then(|ref_id| id_to_node.get(ref_id).copied())
                            .is_some_and(|src_node| reaches(node.id(), src_node))
                    });
                    for tok in toks {
                        if !finite_cycle_heads.contains(&node.id())
                            && has_non_cyclic_seed
                            && let Some(ref_id) = extract_syncbase_id(tok)
                            && let Some(&src_node) = id_to_node.get(ref_id)
                            && reaches(node.id(), src_node)
                        {
                            continue;
                        }
                        parse_begin_token_all(tok, &map, &mut list);
                    }
                    sort_and_dedup_smil_begins(&mut list);
                    list.truncate(MAX_SMIL_INSTANCES);
                    if list.is_empty() {
                        if map.remove(id).is_some() {
                            changed = true;
                        }
                        continue;
                    }
                    list
                } else {
                    vec![SmilBegin {
                        time: SmilTime::ZERO,
                        strict_after: None,
                        is_cyclic: false,
                    }]
                };
                if is_head {
                    for b in &mut begins {
                        b.is_cyclic = true;
                    }
                } else if !node_cycle_periods.contains_key(&node.id())
                    && let Some(raw_end) =
                        node.attribute("end").map(str::trim).filter(|s| !s.is_empty())
                    && !raw_end
                        .split(';')
                        .any(|tok| tok.trim().eq_ignore_ascii_case("indefinite"))
                    && let Some(max_end) = parse_end_times(raw_end, &begins, &map, None)
                        .0
                        .into_iter()
                        .filter(|t| t.is_finite())
                        .max()
                    && let Some(rb) = raw_begin
                {
                    let mut extra = Vec::new();
                    for tok in rb.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some(ref_id) = extract_syncbase_id(tok)
                            && let Some(periods) = cyclic_id_periods.get(ref_id)
                        {
                            let mut plist = Vec::new();
                            parse_begin_token_all(tok, &map, &mut plist);
                            for b in plist {
                                if !b.is_cyclic {
                                    continue;
                                }
                                for &p in periods {
                                    if !p.is_positive() {
                                        continue;
                                    }
                                    let mut cur = b.time;
                                    for _ in 0..MAX_SMIL_INSTANCES {
                                        cur = cur.add(p);
                                        if cur > max_end {
                                            break;
                                        }
                                        extra.push(SmilBegin {
                                            time: cur,
                                            strict_after: None,
                                            is_cyclic: false,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if !extra.is_empty() {
                        begins.extend(extra);
                        sort_and_dedup_smil_begins(&mut begins);
                        begins.truncate(MAX_SMIL_INSTANCES);
                    }
                }
                let restart_always = !node.attribute("restart").is_some_and(|r| {
                    let t = r.trim();
                    t.eq_ignore_ascii_case("never") || t.eq_ignore_ascii_case("whenNotActive")
                });
                let self_cyc_period = node_cycle_periods.get(&node.id()).copied().filter(|p| p.is_positive());
                let entries: Vec<SmilIdEntry> =
                    compute_smil_intervals(node, &begins, &map, Some(&cyclic_id_periods))
                        .into_iter()
                        .map(|iv| {
                            let mut end = iv.end;
                            let mut active_dur = iv.active_dur;
                            if restart_always
                                && (iv.is_cyclic || is_head)
                                && let Some(p) = self_cyc_period
                            {
                                let next_restart = iv.begin.add(p);
                                if end > next_restart {
                                    end = next_restart;
                                    active_dur = p;
                                }
                            }
                            SmilIdEntry {
                                begin: iv.begin,
                                begin_strict_after: iv.strict_after,
                                end,
                                has_pos_dur: active_dur.is_positive(),
                                is_cyclic: iv.is_cyclic,
                            }
                        })
                        .collect();
                let same = map.get(id).is_some_and(|prev| prev == &entries);
                if !same {
                    map.insert(id.to_owned(), entries);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    SmilSchedule {
        id_timings: map,
        node_cycle_periods,
        cyclic_id_periods,
        cycle_heads,
        cyclic_ids,
    }
}

fn effective_cycle_period(
    cycle_period: Option<SmilTime>,
    smil_intervals: &[SmilInterval],
    restart_when_not_active: bool,
) -> Option<SmilTime> {
    let period = cycle_period?;
    if !restart_when_not_active {
        return Some(period);
    }
    let mut eff = period;
    for iv in smil_intervals {
        if iv.active_dur > period {
            let stride = iv.active_dur.ceil_div_positive(period)?;
            eff = eff.max(period.mul_i128(stride));
        }
    }
    Some(eff)
}

fn extract_syncbase_id(token: &str) -> Option<&str> {
    let (id, tail) = token.trim().split_once('.')?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    if tail.starts_with("end") || tail.starts_with("begin") {
        Some(id)
    } else {
        None
    }
}

fn parse_smil_track(node: Node<'_, '_>, schedule: &SmilSchedule) -> Option<SmilTrack> {
    let tag = node.tag_name().name();
    if !matches!(
        tag,
        "animate" | "animateColor" | "animateTransform" | "animateMotion" | "set"
    ) {
        return None;
    }

    let cycle_period_opt = schedule.node_cycle_periods.get(&node.id()).copied();
    let is_cycle_head = schedule.cycle_heads.contains(&node.id());
    let smil_begins: Vec<SmilBegin> = if cycle_period_opt.is_some() {
        if is_cycle_head {
            if let Some(raw_b) = node.attribute("begin").filter(|b| !b.trim().is_empty()) {
                let mut list = Vec::new();
                for tok in raw_b.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(ref_id) = extract_syncbase_id(tok)
                        && schedule.cyclic_ids.contains(ref_id)
                    {
                        continue;
                    }
                    parse_begin_token_all(tok, &schedule.id_timings, &mut list);
                }
                sort_and_dedup_smil_begins(&mut list);
                if list.is_empty() {
                    vec![parse_begin_first(Some(raw_b), &schedule.id_timings).unwrap_or(
                        SmilBegin {
                            time: SmilTime::ZERO,
                            strict_after: None,
                            is_cyclic: false,
                        },
                    )]
                } else {
                    list
                }
            } else {
                vec![SmilBegin {
                    time: SmilTime::ZERO,
                    strict_after: None,
                    is_cyclic: false,
                }]
            }
        } else if let Some(raw_b) = node.attribute("begin").filter(|b| !b.trim().is_empty()) {
            let mut list = Vec::new();
            for tok in raw_b.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                parse_begin_token_all(tok, &schedule.id_timings, &mut list);
            }
            sort_and_dedup_smil_begins(&mut list);
            if list.is_empty() {
                return None;
            }
            list
        } else {
            vec![SmilBegin {
                time: SmilTime::ZERO,
                strict_after: None,
                is_cyclic: false,
            }]
        }
    } else if node.attribute("begin").is_some_and(|b| !b.trim().is_empty()) {
        let mut list = parse_begin_all(node.attribute("begin"), &schedule.id_timings);
        if list.is_empty() {
            return None;
        }
        // If a downstream node is capped by a finite explicit `end` (so it was excluded from
        // `node_cycle_periods`) while referencing a cyclic upstream `begin`, expand its cyclic
        // start instances up to the finite `end` cap.
        if cycle_period_opt.is_none()
            && !schedule.cyclic_id_periods.is_empty()
            && let Some(raw_end) = node.attribute("end").map(str::trim).filter(|s| !s.is_empty())
            && !raw_end
                .split(';')
                .any(|tok| tok.trim().eq_ignore_ascii_case("indefinite"))
            && let Some(max_end) = parse_end_times(raw_end, &list, &schedule.id_timings, None)
                .0
                .into_iter()
                .filter(|t| t.is_finite())
                .max()
            && let Some(raw_b) = node.attribute("begin")
        {
            let mut extra = Vec::new();
            for tok in raw_b.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(ref_id) = extract_syncbase_id(tok)
                    && let Some(periods) = schedule.cyclic_id_periods.get(ref_id)
                {
                    let mut plist = Vec::new();
                    parse_begin_token_all(tok, &schedule.id_timings, &mut plist);
                    for b in plist {
                        if !b.is_cyclic {
                            continue;
                        }
                        for &p in periods {
                            if !p.is_positive() {
                                continue;
                            }
                            let mut cur = b.time;
                            for _ in 0..MAX_SMIL_INSTANCES {
                                cur = cur.add(p);
                                if cur > max_end {
                                    break;
                                }
                                extra.push(SmilBegin {
                                    time: cur,
                                    strict_after: None,
                                    is_cyclic: false,
                                });
                            }
                        }
                    }
                }
            }
            if !extra.is_empty() {
                list.extend(extra);
                sort_and_dedup_smil_begins(&mut list);
                list.truncate(MAX_SMIL_INSTANCES);
            }
        }
        list
    } else {
        vec![SmilBegin {
            time: SmilTime::ZERO,
            strict_after: None,
            is_cyclic: false,
        }]
    };
    // Track `(begin_time, period)` pairs for starts that repeat periodically (including downstream
    // nodes triggered by multiple independent upstream cycles such as `begin="a.begin;b.begin"`).
    let periodic_begins: Vec<(SmilTime, SmilTime)> = if let Some(cp) = cycle_period_opt {
        if is_cycle_head {
            let head_periods: &[SmilTime] = node
                .attribute("id")
                .and_then(|id| schedule.cyclic_id_periods.get(id))
                .filter(|ps| !ps.is_empty())
                .map_or(std::slice::from_ref(&cp), Vec::as_slice);
            let mut pairs = Vec::new();
            for b in &smil_begins {
                for &p in head_periods {
                    if !pairs.contains(&(b.time, p)) && pairs.len() < 32 {
                        pairs.push((b.time, p));
                    }
                }
            }
            pairs
        } else if let Some(raw_b) = node.attribute("begin") {
            let mut pairs = Vec::new();
            for tok in raw_b.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(ref_id) = extract_syncbase_id(tok)
                    && schedule.cyclic_ids.contains(ref_id)
                {
                    let mut plist = Vec::new();
                    parse_begin_token_all(tok, &schedule.id_timings, &mut plist);
                    let periods: &[SmilTime] = schedule
                        .cyclic_id_periods
                        .get(ref_id)
                        .map_or(std::slice::from_ref(&cp), Vec::as_slice);
                    for b in plist {
                        if !b.is_cyclic {
                            continue;
                        }
                        for &p in periods {
                            if !pairs.contains(&(b.time, p)) && pairs.len() < 32 {
                                pairs.push((b.time, p));
                            }
                        }
                    }
                }
            }
            pairs
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let begins: Vec<f64> = smil_begins.iter().map(|sb| sb.time.as_secs_f64()).collect();
    let fill_forwards = node
        .attribute("fill")
        .is_some_and(|v| v.eq_ignore_ascii_case("freeze"));
    let restart_when_not_active = node
        .attribute("restart")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("whenNotActive"));

    if tag == "animateMotion" {
        let mpath_node = node
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "mpath")
            .and_then(|mp| {
                mp.attribute("href")
                    .or_else(|| mp.attribute(("http://www.w3.org/1999/xlink", "href")))
            })
            .and_then(|h| h.trim().strip_prefix('#'))
            .and_then(|id| {
                node.document()
                    .descendants()
                    .find(|n| n.is_element() && n.attribute("id") == Some(id))
            });
        let mpath_d = mpath_node
            .and_then(|p| p.attribute("d"))
            .map(|d| d.trim().to_owned());
        let mpath_has_anim_d = mpath_node.is_some_and(|p| {
            let pid = p.attribute("id");
            p.children().any(|c| {
                c.is_element()
                    && matches!(c.tag_name().name(), "animate" | "set")
                    && c.attribute("attributeName")
                        .is_some_and(|a| a.trim() == "d")
            }) || pid.is_some_and(|id| {
                let target_hash = format!("#{id}");
                node.document().descendants().any(|c| {
                    c.is_element()
                        && matches!(c.tag_name().name(), "animate" | "set")
                        && c.attribute("attributeName")
                            .is_some_and(|a| a.trim() == "d")
                        && c.attribute("href")
                            .or_else(|| c.attribute(("http://www.w3.org/1999/xlink", "href")))
                            .is_some_and(|h| h.trim() == target_hash)
                })
            })
        });
        let synth_motion_path = || -> Option<(String, Vec<f64>)> {
            let parse_pt = |s: &str| -> Option<(f32, f32)> {
                let nums = parse_number_list(s);
                if nums.len() >= 2 {
                    Some((nums[0], nums[1]))
                } else {
                    None
                }
            };
            let pts: Vec<(f32, f32)> = if let Some(raw_vals) = node.attribute("values") {
                raw_vals
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter_map(parse_pt)
                    .collect()
            } else if let (Some(from), Some(to)) = (node.attribute("from"), node.attribute("to")) {
                vec![parse_pt(from)?, parse_pt(to)?]
            } else if let (Some(from), Some(by)) = (node.attribute("from"), node.attribute("by")) {
                let (fx, fy) = parse_pt(from)?;
                let (bx, by) = parse_pt(by)?;
                vec![(fx, fy), (fx + bx, fy + by)]
            } else if let Some(to) = node.attribute("to") {
                vec![(0.0, 0.0), parse_pt(to)?]
            } else {
                let by = node.attribute("by")?;
                vec![(0.0, 0.0), parse_pt(by)?]
            };
            if pts.is_empty() {
                return None;
            }
            let mut d = String::new();
            let _ = write!(d, "M{} {}", fmt_num(pts[0].0), fmt_num(pts[0].1));
            let mut cum = Vec::with_capacity(pts.len());
            cum.push(0.0f64);
            let mut total = 0.0f64;
            for w in pts.windows(2) {
                let _ = write!(d, " L{} {}", fmt_num(w[1].0), fmt_num(w[1].1));
                total += f64::from(w[1].0 - w[0].0).d_hypot(f64::from(w[1].1 - w[0].1));
                cum.push(total);
            }
            let synth_kp = if pts.len() >= 3 && total > 0.0 {
                cum.into_iter().map(|c| c / total).collect()
            } else {
                Vec::new()
            };
            Some((d, synth_kp))
        };
        let has_mpath = mpath_d.as_ref().is_some_and(|s| !s.is_empty()) || mpath_has_anim_d;
        let mut synth_key_points = Vec::new();
        let path_d = mpath_d
            .filter(|s| !s.is_empty())
            .or_else(|| mpath_has_anim_d.then(String::new))
            .or_else(|| node.attribute("path").map(|s| s.trim().to_owned()))
            .filter(|s| !s.is_empty() || mpath_has_anim_d)
            .or_else(|| {
                let (d, kp) = synth_motion_path()?;
                synth_key_points = kp;
                Some(d)
            })?;
        let calc_mode = match node.attribute("calcMode").map(str::trim) {
            Some(m) if m.eq_ignore_ascii_case("discrete") => CalcMode::Discrete,
            Some(m) if m.eq_ignore_ascii_case("spline") => CalcMode::Spline,
            Some(m) if m.eq_ignore_ascii_case("linear") => CalcMode::Linear,
            _ => CalcMode::Paced,
        };
        let motion_rotate = match node.attribute("rotate").map(str::trim) {
            Some(r) if r.eq_ignore_ascii_case("auto") => MotionRotate::Auto,
            Some(r) if r.eq_ignore_ascii_case("auto-reverse") => MotionRotate::AutoReverse,
            Some(r) => parse_css_angle_deg(r)
                .map(MotionRotate::Angle)
                .unwrap_or(MotionRotate::None),
            None => MotionRotate::None,
        };
        let raw_dur = node.attribute("dur").map(str::trim);
        let dur_indefinite =
            raw_dur.is_none() || raw_dur.is_some_and(|s| s.eq_ignore_ascii_case("indefinite"));
        let dur_time = if dur_indefinite {
            SmilTime::Indefinite
        } else {
            let d = raw_dur.and_then(SmilTime::parse_finite_clock)?;
            if !d.is_positive() {
                return None;
            }
            d
        };
        let smil_intervals = compute_smil_intervals(
            node,
            &smil_begins,
            &schedule.id_timings,
            Some(&schedule.cyclic_id_periods),
        );
        if smil_intervals.is_empty() {
            return None;
        }
        let dur = if dur_indefinite {
            smil_intervals
                .iter()
                .filter(|iv| iv.active_dur.is_finite())
                .map(|iv| iv.active_dur.as_secs_f64())
                .find(|&d| d > 0.0)
                .unwrap_or(1.0)
        } else {
            dur_time.as_secs_f64()
        };
        let (_, repeat_count) = if dur_indefinite {
            (false, 1.0)
        } else {
            parse_smil_repeat_f64(node, dur)
        };
        let indefinite = smil_intervals.iter().any(|iv| iv.end.is_indefinite());
        let cycle_period = if indefinite && restart_when_not_active {
            None
        } else {
            effective_cycle_period(cycle_period_opt, &smil_intervals, restart_when_not_active)
        };
        let key_times: Vec<f64> = node
            .attribute("keyTimes")
            .map(|kt| {
                kt.split(';')
                    .filter_map(|s| s.trim().parse::<f64>().ok())
                    .collect()
            })
            .unwrap_or_default();
        let mut key_points: Vec<f64> = node
            .attribute("keyPoints")
            .map(|kp| {
                kp.split(';')
                    .filter_map(|s| s.trim().parse::<f64>().ok())
                    .collect()
            })
            .unwrap_or_default();
        if key_points.is_empty() && !synth_key_points.is_empty() {
            key_points = synth_key_points;
        }
        let key_splines: Vec<[f32; 4]> = node
            .attribute("keySplines")
            .map(|ks| {
                ks.split(';')
                    .filter_map(|seg| {
                        let nums = parse_number_list(seg);
                        if nums.len() == 4 {
                            Some([nums[0], nums[1], nums[2], nums[3]])
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let force_additive_motion_by =
            !has_mpath
                && node.attribute("from").is_none()
                && node.attribute("values").is_none()
                && node.attribute("path").is_none()
                && node.attribute("by").is_some();
        let additive_sum = force_additive_motion_by
            || node
                .attribute("additive")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("sum"));
        let accumulate_sum = node
            .attribute("accumulate")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("sum"));
        return Some(SmilTrack {
            attr: "transform".to_owned(),
            transform_type: None,
            motion_path: Some(path_d),
            motion_rotate,
            additive_sum,
            accumulate_sum,
            by_delta: None,
            values: Vec::new(),
            key_times,
            key_points,
            key_splines,
            calc_mode,
            timing: Timing {
                begins,
                smil_intervals,
                dur,
                indefinite,
                repeat_count,
                fill_forwards,
                fill_backwards: false,
                cycle_period,
                periodic_begins,
                restart_when_not_active,
            },
        });
    }

    let attr = node.attribute("attributeName")?.trim().to_owned();
    if attr.is_empty()
        || !attr
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b':')
        || !attr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
    {
        return None;
    }
    let transform_type = if tag == "animateTransform" {
        Some(node.attribute("type").unwrap_or("translate").trim().to_owned())
    } else {
        None
    };

    if tag == "set" {
        let to = node.attribute("to")?.trim().to_owned();
        let smil_intervals = compute_smil_intervals(
            node,
            &smil_begins,
            &schedule.id_timings,
            Some(&schedule.cyclic_id_periods),
        );
        if smil_intervals.is_empty() {
            return None;
        }
        let indefinite = smil_intervals.iter().any(|iv| iv.end.is_indefinite());
        let dur = node
            .attribute("dur")
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("indefinite"))
            .and_then(|s| SmilTime::parse_finite_clock(s).filter(|d| d.is_positive()))
            .map_or(1.0, SmilTime::as_secs_f64);
        let cycle_period = if indefinite {
            None
        } else {
            effective_cycle_period(cycle_period_opt, &smil_intervals, restart_when_not_active)
        };
        return Some(SmilTrack {
            attr,
            transform_type: None,
            motion_path: None,
            motion_rotate: MotionRotate::None,
            additive_sum: false,
            accumulate_sum: false,
            by_delta: None,
            values: vec![to],
            key_times: vec![0.0],
            key_points: Vec::new(),
            key_splines: Vec::new(),
            calc_mode: CalcMode::Discrete,
            timing: Timing {
                begins,
                smil_intervals,
                dur,
                indefinite,
                repeat_count: if indefinite { f64::INFINITY } else { 1.0 },
                fill_forwards,
                fill_backwards: false,
                cycle_period,
                periodic_begins,
                restart_when_not_active,
            },
        });
    }

    let raw_dur = node.attribute("dur").map(str::trim);
    let dur_indefinite =
        raw_dur.is_none() || raw_dur.is_some_and(|s| s.eq_ignore_ascii_case("indefinite"));
    let dur_time = if dur_indefinite {
        SmilTime::Indefinite
    } else {
        let d = raw_dur.and_then(SmilTime::parse_finite_clock)?;
        if !d.is_positive() {
            return None;
        }
        d
    };
    let smil_intervals = compute_smil_intervals(
        node,
        &smil_begins,
        &schedule.id_timings,
        Some(&schedule.cyclic_id_periods),
    );
    if smil_intervals.is_empty() {
        return None;
    }
    let dur = if dur_indefinite {
        smil_intervals
            .iter()
            .filter(|iv| iv.active_dur.is_finite())
            .map(|iv| iv.active_dur.as_secs_f64())
            .find(|&d| d > 0.0)
            .unwrap_or(1.0)
    } else {
        dur_time.as_secs_f64()
    };
    let (_, repeat_count) = if dur_indefinite {
        (false, 1.0)
    } else {
        parse_smil_repeat_f64(node, dur)
    };
    let indefinite = smil_intervals.iter().any(|iv| iv.end.is_indefinite());
    let cycle_period = if indefinite && restart_when_not_active {
        None
    } else {
        effective_cycle_period(cycle_period_opt, &smil_intervals, restart_when_not_active)
    };

    let mut force_additive_by = false;
    let mut dynamic_by_delta: Option<String> = None;
    let values: Vec<String> = if let Some(raw_values) = node.attribute("values") {
        raw_values
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else if let (Some(from), Some(to)) = (node.attribute("from"), node.attribute("to")) {
        vec![from.trim().to_owned(), to.trim().to_owned()]
    } else if let (Some(from), Some(by)) = (node.attribute("from"), node.attribute("by")) {
        let f = from.trim();
        let b = by.trim();
        if transform_type.is_none() && (f.contains('%') || b.contains('%')) {
            dynamic_by_delta = Some(b.to_owned());
        }
        let target_node = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
            .and_then(|h| h.trim().strip_prefix('#'))
            .and_then(|id| {
                node.document()
                    .descendants()
                    .find(|n| n.is_element() && n.attribute("id") == Some(id))
            })
            .or_else(|| node.parent_element())
            .unwrap_or(node);
        let target_tag = target_node.tag_name().name();
        let is_obb_server = (matches!(target_tag, "linearGradient" | "radialGradient")
            && !target_node
                .attribute("gradientUnits")
                .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")))
            || (target_tag == "pattern"
                && !target_node
                    .attribute("patternUnits")
                    .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")))
            || (target_tag == "mask"
                && !target_node
                    .attribute("maskUnits")
                    .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse")));
        let vb = if is_obb_server {
            [0.0, 0.0, 1.0, 1.0]
        } else {
            let vb_anchor = if target_tag == "svg"
                && matches!(attr.as_str(), "x" | "y" | "width" | "height")
            {
                target_node.parent_element().unwrap_or(target_node)
            } else {
                target_node
            };
            nearest_svg_view_box(vb_anchor)
        };
        let end = if let Some(ref tf_type) = transform_type {
            add_smil_transform_value(tf_type, f, b)
        } else {
            add_smil_attr_value(&attr, f, b, vb)
        };
        vec![f.to_owned(), end]
    } else if let Some(to) = node.attribute("to") {
        // Initial value comes from underlying sandwich value / base attribute at evaluation time.
        vec![String::new(), to.trim().to_owned()]
    } else {
        let by = node.attribute("by")?;
        // Per SMIL 3.0 §3.2.2, `by`-only animation is equivalent to `from="0" to=by additive="sum"`.
        force_additive_by = true;
        vec!["0".to_owned(), by.trim().to_owned()]
    };
    if values.is_empty() {
        return None;
    }

    let calc_mode = match node.attribute("calcMode").map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("discrete") => CalcMode::Discrete,
        Some(m) if m.eq_ignore_ascii_case("spline") => CalcMode::Spline,
        Some(m) if m.eq_ignore_ascii_case("paced") => CalcMode::Paced,
        _ => CalcMode::Linear,
    };

    let key_times: Vec<f64> = if let Some(raw_kt) = node.attribute("keyTimes") {
        let parts: Vec<&str> = raw_kt
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let parsed: Option<Vec<f64>> = parts
            .iter()
            .map(|s| s.parse::<f64>().ok().filter(|v| v.is_finite()))
            .collect();
        let kt = parsed?;
        if calc_mode != CalcMode::Paced
            && (kt.len() != values.len()
                || kt.first().is_none_or(|&v| v != 0.0)
                || kt.iter().any(|&v| !(0.0..=1.0).contains(&v))
                || kt.windows(2).any(|w| w[1] < w[0])
                || (calc_mode != CalcMode::Discrete
                    && kt.len() >= 2
                    && kt.last().is_none_or(|&v| (v - 1.0).abs() > 1e-12)))
        {
            return None;
        }
        kt
    } else {
        Vec::new()
    };

    let key_splines: Vec<[f32; 4]> = node
        .attribute("keySplines")
        .map(|ks| {
            ks.split(';')
                .filter_map(|seg| {
                    let nums = parse_number_list(seg);
                    if nums.len() == 4 {
                        Some([nums[0], nums[1], nums[2], nums[3]])
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let additive_sum = force_additive_by
        || node
            .attribute("additive")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("sum"));
    let accumulate_sum = node
        .attribute("accumulate")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("sum"));

    Some(SmilTrack {
        attr,
        transform_type,
        motion_path: None,
        motion_rotate: MotionRotate::None,
        additive_sum,
        accumulate_sum,
        by_delta: dynamic_by_delta,
        values,
        key_times,
        key_points: Vec::new(),
        key_splines,
        calc_mode,
        timing: Timing {
            begins,
            smil_intervals,
            dur,
            indefinite,
            repeat_count,
            fill_forwards,
            fill_backwards: false,
            cycle_period,
            periodic_begins,
            restart_when_not_active,
        },
    })
}

fn nearest_svg_view_box(node: Node<'_, '_>) -> [f32; 4] {
    let mut svgs: Vec<Node<'_, '_>> = node
        .ancestors()
        .filter(|n| n.is_element() && n.tag_name().name() == "svg")
        .collect();
    svgs.reverse();
    let mut vb = [0.0f32, 0.0, 0.0, 0.0];
    for anc in svgs {
        if let Some(vb_attr) = anc.attribute("viewBox") {
            let nums = parse_number_list(vb_attr);
            if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                vb = [nums[0], nums[1], nums[2], nums[3]];
                continue;
            }
        }
        let parse_dim = |raw: &str, base: f32| -> Option<f32> {
            let t = raw.trim();
            if let Some(p) = t.strip_suffix('%') {
                p.trim().parse::<f32>().ok().map(|v| v / 100.0 * base)
            } else {
                parse_px_attr(t)
            }
        };
        let w = anc
            .attribute("width")
            .and_then(|s| parse_dim(s, vb[2]))
            .filter(|&v| v > 0.0)
            .unwrap_or(vb[2]);
        let h = anc
            .attribute("height")
            .and_then(|s| parse_dim(s, vb[3]))
            .filter(|&v| v > 0.0)
            .unwrap_or(vb[3]);
        if w > 0.0 || h > 0.0 {
            vb = [0.0, 0.0, w, h];
        }
    }
    vb
}

fn parse_repeat_count_f64(raw: Option<&str>) -> (bool, f64) {
    match raw {
        Some(v) if v.trim().eq_ignore_ascii_case("indefinite") => (true, f64::INFINITY),
        Some(v) => match v.trim().parse::<f64>() {
            Ok(n) if n.is_finite() && n > 0.0 => (false, n),
            _ => (false, 1.0),
        },
        None => (false, 1.0),
    }
}

fn parse_smil_repeat_f64(node: Node<'_, '_>, dur: f64) -> (bool, f64) {
    let raw_rc = node
        .attribute("repeatCount")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_rd = node
        .attribute("repeatDur")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let parsed_rd: Option<Option<f64>> = raw_rd.and_then(|rd_str| {
        if rd_str.eq_ignore_ascii_case("indefinite") {
            Some(None)
        } else {
            parse_duration_f64(Some(rd_str))
                .filter(|&d| d.is_finite() && d > 0.0)
                .map(Some)
        }
    });
    let (rc_indef, rc_val) = match raw_rc {
        Some(_) => parse_repeat_count_f64(raw_rc),
        None if parsed_rd.is_some() => (true, f64::INFINITY),
        None => (false, 1.0),
    };
    let Some(Some(rd_secs)) = parsed_rd else {
        return (rc_indef, rc_val);
    };
    if dur <= 0.0 {
        return (false, 1.0);
    }
    let rd_reps = rd_secs / dur;
    if rc_indef {
        (false, rd_reps)
    } else {
        (false, rc_val.min(rd_reps))
    }
}

fn frozen_iteration_progress(repeat_count: f64) -> (i64, f64) {
    if !repeat_count.is_finite() || repeat_count <= 0.0 {
        return (0, 0.0);
    }
    const MAX_EXACT_F64_INT: f64 = 4_503_599_627_370_496.0; // 2^52
    if repeat_count >= MAX_EXACT_F64_INT {
        return (((repeat_count % 2.0) as i64).abs(), 1.0);
    }
    // In the first incomplete cycle (`0 < repeat_count < 1`), preserve every strictly positive
    // fractional progress (e.g. `0.5µs / 1s = 5e-7`) instead of snapping to `1.0`.
    if repeat_count < 1.0 {
        return (0, repeat_count.clamp(0.0, 1.0));
    }
    let frac = repeat_count.fract();
    if frac < 1e-12 {
        let final_cycle = (repeat_count.floor() as i64).saturating_sub(1).max(0);
        (final_cycle, 1.0)
    } else if (1.0 - frac) < 1e-12 {
        let final_cycle = (repeat_count.round() as i64).saturating_sub(1).max(0);
        (final_cycle, 1.0)
    } else {
        (repeat_count.floor() as i64, frac.clamp(0.0, 1.0))
    }
}

fn reached_time_boundary(time: f32, target: f64) -> bool {
    let time64 = f64::from(time);
    time64 >= target
        || (target.is_finite()
            && time >= (target as f32)
            && (target - time64) <= f64::from(f32::EPSILON) * target.abs().max(1.0))
}

fn elapsed_since_begin(time: f32, begin: f64) -> f64 {
    if begin.is_finite() && time == (begin as f32) {
        0.0
    } else {
        (f64::from(time) - begin).max(0.0)
    }
}

/// Returns `true` when `time` (at public `f32` precision) has reached `target`,
/// accounting for `f32` rounding ONLY when `target` is strictly later than `prev_boundary`
/// at both `f64` and `f32` precision (so sub-ULP intervals like `delay=1s, dur=1e-8s`,
/// `delay=1s, dur=1e-20s`, or `delay=1.1s, dur=1e-20s` never jump forward from their
/// start timestamp to their end or next-cycle timestamp).
fn reached_distinct_time_boundary(time: f32, prev_boundary: f64, target: f64) -> bool {
    if !target.is_finite() || !prev_boundary.is_finite() || target <= prev_boundary {
        return false;
    }
    if time == (prev_boundary as f32) && (target as f32) <= (prev_boundary as f32) {
        return false;
    }
    let time64 = f64::from(time);
    if time64 >= target {
        return true;
    }
    (target as f32) > (prev_boundary as f32)
        && time >= (target as f32)
        && (target - time64) <= f64::from(f32::EPSILON) * target.abs().max(1.0)
}

fn reached_finite_end(time: f32, begin: f64, elapsed: f64, active_dur: f64, end: f64) -> bool {
    if active_dur <= 0.0 {
        return true;
    }
    if elapsed <= 0.0 {
        return false;
    }
    elapsed >= active_dur || reached_distinct_time_boundary(time, begin, end)
}

/// Computes `(cycle_index_or_parity, cycle_progress, cycle_start_time)` without integer overflow
/// even for sub-attosecond durations (`dur = 1e-20s`) where `elapsed / dur` exceeds `i64::MAX`.
fn repeat_cycle_at(time: f32, begin: f64, elapsed: f64, dur: f64) -> (i64, f64, f64) {
    if dur <= 0.0 || !dur.is_finite() || elapsed <= 0.0 {
        return (0, 0.0, begin);
    }
    const MAX_EXACT_F64_INT: f64 = 4_503_599_627_370_496.0; // 2^52
    let cycles_f = (elapsed / dur).floor();
    if !cycles_f.is_finite() || cycles_f >= MAX_EXACT_F64_INT {
        let wrapped = elapsed.rem_euclid(dur);
        let parity = if cycles_f.is_finite() {
            (cycles_f.rem_euclid(2.0) as i64).clamp(0, 1)
        } else {
            0
        };
        let cycle_start = begin + elapsed - wrapped;
        return (parity, (wrapped / dur).clamp(0.0, 1.0), cycle_start);
    }
    let mut idx = cycles_f.max(0.0) as i64;
    let cycle_start = begin + (idx as f64) * dur;
    let next_boundary = begin + ((idx + 1) as f64) * dur;
    if reached_distinct_time_boundary(time, cycle_start, next_boundary) {
        idx += 1;
        return (idx, 0.0, next_boundary);
    }
    let cycle_elapsed = (elapsed - (idx as f64) * dur).max(0.0);
    (idx, (cycle_elapsed / dur).clamp(0.0, 1.0), cycle_start)
}

fn reached_unit_stop(t: f64, stop: f64) -> bool {
    t >= stop || (t as f32 >= stop as f32 && (stop - t) <= f64::from(f32::EPSILON))
}

fn reached_stop_at(
    t: f64,
    prev_stop: f64,
    stop: f64,
    time: f32,
    cycle_map: Option<(f64, f64, bool)>,
) -> bool {
    if t >= stop {
        return true;
    }
    match cycle_map {
        Some((cycle_start, dur, false)) => reached_distinct_time_boundary(
            time,
            cycle_start + prev_stop * dur,
            cycle_start + stop * dur,
        ),
        Some((cycle_start, dur, true)) => {
            let target = cycle_start + (1.0 - stop) * dur;
            let prev_t = cycle_start + (1.0 - prev_stop) * dur;
            target.is_finite()
                && prev_t.is_finite()
                && (target as f32) < (prev_t as f32)
                && time == (target as f32)
                && (f64::from(time) - target).abs()
                    <= f64::from(f32::EPSILON) * target.abs().max(1.0)
        }
        None => reached_unit_stop(t, stop),
    }
}

fn eval_motion_progress(track: &SmilTrack, t: f64) -> f32 {
    let t_clamped = t.clamp(0.0, 1.0);
    // Per SVG 1.1 §19.2.12, `calcMode="paced"` ignores `keyTimes` and `keyPoints`.
    if track.calc_mode == CalcMode::Paced {
        return t_clamped as f32;
    }
    let has_kp = track.key_points.len() >= 2;
    let map_kp = |seg: usize, frac: f32, segs: usize| -> f32 {
        if has_kp && track.key_points.len() == segs + 1 {
            let p0 = track.key_points[seg].clamp(0.0, 1.0);
            let p1 = track.key_points[seg + 1].clamp(0.0, 1.0);
            (p0 + (p1 - p0) * f64::from(frac)).clamp(0.0, 1.0) as f32
        } else {
            ((seg as f32) + frac) / (segs as f32)
        }
    };
    if track.calc_mode == CalcMode::Discrete {
        if has_kp {
            let n = track.key_points.len();
            let times: Vec<f64> = if track.key_times.len() == n {
                track.key_times.clone()
            } else {
                (0..n).map(|i| i as f64 / n as f64).collect()
            };
            let mut seg = 0;
            while seg + 1 < n && t_clamped + 1e-12 >= times[seg + 1] {
                seg += 1;
            }
            return track.key_points[seg].clamp(0.0, 1.0) as f32;
        }
        if track.key_times.len() >= 2 {
            let n = track.key_times.len();
            let mut seg = 0;
            while seg + 1 < n && t_clamped + 1e-12 >= track.key_times[seg + 1] {
                seg += 1;
            }
            return (seg as f32 + 0.5) / (n as f32);
        }
        return t_clamped as f32;
    }
    if track.calc_mode == CalcMode::Spline && !track.key_splines.is_empty() {
        let segs = track.key_splines.len();
        let times: Vec<f64> = if track.key_times.len() == segs + 1 {
            track.key_times.clone()
        } else {
            (0..=segs).map(|i| i as f64 / segs as f64).collect()
        };
        if t_clamped <= times[0] {
            return if has_kp && track.key_points.len() == segs + 1 {
                track.key_points[0].clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
        }
        if t_clamped >= times[segs] {
            return if has_kp && track.key_points.len() == segs + 1 {
                track.key_points[segs].clamp(0.0, 1.0) as f32
            } else {
                1.0
            };
        }
        let mut seg = 0;
        while seg + 1 < segs && t_clamped > times[seg + 1] {
            seg += 1;
        }
        let t0 = times[seg];
        let t1 = times[seg + 1];
        let local = if (t1 - t0).abs() < 1e-12 {
            1.0_f32
        } else {
            ((t_clamped - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32
        };
        let s = track.key_splines[seg];
        let eased = solve_cubic_bezier(local, s[0], s[1], s[2], s[3]);
        return map_kp(seg, eased, segs);
    }
    let seg_count = if has_kp {
        Some(track.key_points.len() - 1)
    } else if track.key_times.len() >= 2 {
        Some(track.key_times.len() - 1)
    } else {
        None
    };
    if let Some(segs) = seg_count {
        let times: Vec<f64> = if track.key_times.len() == segs + 1 {
            track.key_times.clone()
        } else {
            (0..=segs).map(|i| i as f64 / segs as f64).collect()
        };
        if t_clamped <= times[0] {
            return map_kp(0, 0.0, segs);
        }
        if t_clamped >= times[segs] {
            return map_kp(segs - 1, 1.0, segs);
        }
        let mut seg = 0;
        while seg + 1 < segs && t_clamped > times[seg + 1] {
            seg += 1;
        }
        let t0 = times[seg];
        let t1 = times[seg + 1];
        let local = if (t1 - t0).abs() < 1e-12 {
            1.0_f32
        } else {
            ((t_clamped - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32
        };
        return map_kp(seg, local, segs);
    }
    t_clamped as f32
}

fn smil_segment_progress(track: &SmilTrack, t: f64) -> f32 {
    let t_clamped = t.clamp(0.0, 1.0);
    match track.calc_mode {
        CalcMode::Discrete => {
            let threshold = if track.key_times.len() >= 2 {
                track.key_times[1]
            } else {
                0.5
            };
            if t_clamped + 1e-12 >= threshold {
                1.0
            } else {
                0.0
            }
        }
        CalcMode::Spline => track
            .key_splines
            .first()
            .map_or(t_clamped as f32, |s| {
                solve_cubic_bezier(t_clamped as f32, s[0], s[1], s[2], s[3])
            }),
        CalcMode::Linear | CalcMode::Paced => t_clamped as f32,
    }
}

fn evaluate_smil_track_timed(
    track: &SmilTrack,
    time: f32,
    base_attr: Option<&str>,
    view_box: [f32; 4],
) -> Option<(bool, SmilTime, String)> {
    if track.values.is_empty() {
        return None;
    }
    let (is_active, started_at, t, cycle_idx) = track.timing.eval_smil_with_cycle(time)?;
    let mut dynamic_track;
    let eff_track = if let Some(ref by_raw) = track.by_delta
        && track.values.len() == 2
        && track.transform_type.is_none()
    {
        let start_val = if track.values[0].contains('%') {
            add_smil_attr_value(&track.attr, &track.values[0], "0", view_box)
        } else {
            track.values[0].clone()
        };
        let end_val = add_smil_attr_value(&track.attr, &track.values[0], by_raw, view_box);
        dynamic_track = track.clone();
        dynamic_track.values[0] = start_val;
        dynamic_track.values[1] = end_val;
        &dynamic_track
    } else {
        track
    };
    let mut value = interpolate_smil_value(eff_track, t, base_attr);
    if eff_track.accumulate_sum
        && cycle_idx > 0
        && let Some(end_val) = eff_track.values.last()
        && let Some(acc_delta) = scale_smil_value_for_accumulate(eff_track, end_val, cycle_idx)
    {
        value = if let Some(ref tf_type) = eff_track.transform_type {
            add_smil_transform_value(tf_type, &value, &acc_delta)
        } else {
            add_smil_attr_value(&eff_track.attr, &value, &acc_delta, view_box)
        };
    }
    Some((is_active, started_at, value))
}

fn interpolate_smil_value(track: &SmilTrack, t: f64, base_attr: Option<&str>) -> String {
    if track.values.len() == 1 {
        return track.values[0].clone();
    }

    let first_owned;
    let first_str = if track.values[0].is_empty() {
        first_owned = base_attr.unwrap_or("0").trim().to_owned();
        first_owned.as_str()
    } else {
        track.values[0].as_str()
    };

    let n = track.values.len();
    let get_val = |idx: usize| -> &str {
        if idx == 0 {
            first_str
        } else {
            track.values[idx].as_str()
        }
    };

    let is_rotate = track
        .transform_type
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("rotate"));
    let times: Vec<f64> = if track.calc_mode == CalcMode::Paced {
        compute_paced_key_times_str(n, &get_val, is_rotate)
            .map(|v| v.into_iter().map(f64::from).collect())
            .unwrap_or_else(|| (0..n).map(|i| i as f64 / (n - 1) as f64).collect())
    } else if track.key_times.len() == n {
        track.key_times.clone()
    } else if track.calc_mode == CalcMode::Discrete {
        (0..n).map(|i| i as f64 / n as f64).collect()
    } else {
        (0..n).map(|i| i as f64 / (n - 1) as f64).collect()
    };

    if track.calc_mode == CalcMode::Discrete {
        let mut seg = 0;
        while seg + 1 < n && t + 1e-12 >= times[seg + 1] {
            seg += 1;
        }
        return get_val(seg).to_owned();
    }

    if t < times[0] {
        return get_val(0).to_owned();
    }
    if t >= times[n - 1] {
        return get_val(n - 1).to_owned();
    }

    let mut seg = 0;
    while seg + 2 < n && t >= times[seg + 1] {
        seg += 1;
    }
    let t0 = times[seg];
    let t1 = times[seg + 1];
    let raw_frac = if (t1 - t0).abs() < 1e-12 {
        1.0_f32
    } else {
        ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32
    };

    let is_path_d = track.attr == "d";
    match track.calc_mode {
        CalcMode::Discrete => get_val(seg).to_owned(),
        CalcMode::Linear | CalcMode::Paced => {
            if is_path_d {
                interpolate_path_d(get_val(seg), get_val(seg + 1), raw_frac)
            } else {
                interpolate_value(get_val(seg), get_val(seg + 1), raw_frac)
            }
        }
        CalcMode::Spline => {
            let eased = track
                .key_splines
                .get(seg)
                .map_or(raw_frac, |s| solve_cubic_bezier(raw_frac, s[0], s[1], s[2], s[3]));
            if is_path_d {
                interpolate_path_d(get_val(seg), get_val(seg + 1), eased)
            } else {
                interpolate_value(get_val(seg), get_val(seg + 1), eased)
            }
        }
    }
}

fn reached_interval_begin(time: f32, iv: &SmilInterval) -> bool {
    if let Some(strict_prev) = iv.strict_after {
        SmilTime::reached_distinct_by_f32(time, strict_prev, iv.begin)
    } else {
        SmilTime::reached_by_f32(time, iv.begin)
    }
}

fn reached_finite_end_smil(
    time: f32,
    begin: SmilTime,
    elapsed: f64,
    active_dur: SmilTime,
    end: SmilTime,
) -> bool {
    if !active_dur.is_positive() {
        return true;
    }
    if elapsed <= 0.0 {
        return false;
    }
    SmilTime::reached_distinct_by_f32(time, begin, end)
}

impl Timing {
    /// Evaluates SMIL timing, returning `(is_active, instance_begin, local_progress)`.
    fn eval_smil(&self, time: f32) -> Option<(bool, SmilTime, f64)> {
        let (active, begin, prog, _) = self.eval_smil_with_cycle(time)?;
        Some((active, begin, prog))
    }

    /// Evaluates SMIL timing, returning `(is_active, instance_begin, local_progress, cycle_idx)`.
    fn eval_smil_with_cycle(&self, time: f32) -> Option<(bool, SmilTime, f64, u64)> {
        let time64 = f64::from(time);
        let dur64 = self.dur;
        if let Some(default_period) = self.cycle_period {
            let fallback_iv;
            let intervals: &[SmilInterval] = if self.smil_intervals.is_empty() {
                let b = SmilTime::from_secs_f64(self.begins.first().copied().unwrap_or(0.0))
                    .unwrap_or(SmilTime::ZERO);
                let sd = SmilTime::from_secs_f64(dur64).unwrap_or(SmilTime::ZERO);
                let ad = SmilTime::from_secs_f64(dur64 * self.repeat_count)
                    .unwrap_or(SmilTime::Indefinite);
                fallback_iv = [SmilInterval {
                    begin: b,
                    strict_after: None,
                    end: b.add(ad),
                    active_dur: ad,
                    simple_dur: sd,
                    is_cyclic: false,
                }];
                &fallback_iv
            } else {
                &self.smil_intervals
            };
            let mut best: Option<(bool, SmilTime, f64, u64)> = None;
            let eval_started = |iv: &SmilInterval, started_at: SmilTime| {
                let wrapped = SmilTime::elapsed_secs_f64(time, started_at);
                let end = started_at.add(iv.active_dur);
                if !reached_finite_end_smil(time, started_at, wrapped, iv.active_dur, end) {
                    let (cyc_idx, cycle) =
                        SmilTime::active_cycle_progress(time, started_at, iv.simple_dur);
                    Some((true, started_at, cycle.clamp(0.0, 1.0), cyc_idx as u64))
                } else if self.fill_forwards {
                    let (cyc_idx, final_progress) =
                        SmilTime::frozen_progress(iv.active_dur, iv.simple_dur);
                    Some((false, started_at, final_progress, cyc_idx as u64))
                } else {
                    None
                }
            };
            for iv in intervals {
                if !reached_interval_begin(time, iv) {
                    continue;
                }
                let mut iv_periods: Vec<SmilTime> = Vec::new();
                if self.periodic_begins.is_empty() {
                    iv_periods.push(default_period);
                } else {
                    for &(pb, p) in &self.periodic_begins {
                        if pb == iv.begin && !iv_periods.contains(&p) {
                            iv_periods.push(p);
                        }
                    }
                }
                if iv_periods.is_empty() {
                    if let Some(c) = eval_started(iv, iv.begin)
                        && best.is_none_or(|b| c.1 >= b.1)
                    {
                        best = Some(c);
                    }
                    continue;
                }
                for period in iv_periods {
                    let eff_period = if self.restart_when_not_active && iv.active_dur > period {
                        if let Some(stride_i) = iv.active_dur.ceil_div_positive(period) {
                            period.mul_i128(stride_i)
                        } else {
                            SmilTime::Indefinite
                        }
                    } else {
                        period
                    };
                    let started_at = if eff_period.is_indefinite() {
                        iv.begin
                    } else {
                        let eff_period64 = eff_period.as_secs_f64();
                        let begin64 = iv.begin.as_secs_f64();
                        let k_f64 = ((time64 - begin64) / eff_period64).floor();
                        let mut k = if k_f64.is_finite() {
                            k_f64.clamp(0.0, 1e15) as i128
                        } else {
                            0
                        };
                        let mut sa = iv.begin.add(eff_period.mul_i128(k));
                        for _ in 0..2 {
                            let next_start = iv.begin.add(eff_period.mul_i128(k + 1));
                            if next_start > sa
                                && SmilTime::reached_distinct_by_f32(time, sa, next_start)
                            {
                                k += 1;
                                sa = next_start;
                            } else {
                                break;
                            }
                        }
                        for _ in 0..2 {
                            if k <= 0 || SmilTime::reached_by_f32(time, sa) {
                                break;
                            }
                            let prev_start = iv.begin.add(eff_period.mul_i128(k - 1));
                            if prev_start >= sa {
                                break;
                            }
                            k -= 1;
                            sa = prev_start;
                        }
                        sa
                    };
                    if let Some(c) = eval_started(iv, started_at)
                        && best.is_none_or(|b| c.1 >= b.1)
                    {
                        best = Some(c);
                    }
                }
            }
            return best;
        }

        // Choose the most recent resolved SMIL interval starting at or before `time`.
        let iv = self
            .smil_intervals
            .iter()
            .rev()
            .find(|iv| reached_interval_begin(time, iv))?;
        let elapsed = SmilTime::elapsed_secs_f64(time, iv.begin);
        if iv.end.is_indefinite() {
            let (cyc_idx, progress) =
                SmilTime::active_cycle_progress(time, iv.begin, iv.simple_dur);
            return Some((true, iv.begin, progress.clamp(0.0, 1.0), cyc_idx as u64));
        }
        if reached_finite_end_smil(time, iv.begin, elapsed, iv.active_dur, iv.end) {
            if self.fill_forwards {
                let (cyc_idx, final_progress) =
                    SmilTime::frozen_progress(iv.active_dur, iv.simple_dur);
                return Some((false, iv.begin, final_progress, cyc_idx as u64));
            }
            return None;
        }
        let (cyc_idx, cycle) = SmilTime::active_cycle_progress(time, iv.begin, iv.simple_dur);
        Some((true, iv.begin, cycle.clamp(0.0, 1.0), cyc_idx as u64))
    }

    /// Evaluates CSS animation timing with full `fill-mode` (`forwards`/`backwards`/`both`) and `direction`,
    /// returning `(directed_progress, optional_active_cycle_time_map)` where the map is
    /// `(cycle_start_time, cycle_dur, is_reversed)`.
    fn local_progress_directed_with_cycle(
        &self,
        time: f32,
        direction: CssDirection,
    ) -> Option<(f64, Option<(f64, f64, bool)>)> {
        let begin = self.begins.first().copied().unwrap_or(0.0);
        let dur = self.dur;
        if !reached_time_boundary(time, begin) {
            if self.fill_backwards {
                return Some((f64::from(direction.initial_progress()), None));
            }
            return None;
        }
        let elapsed = elapsed_since_begin(time, begin);
        let (cycle_idx, raw_cycle, active_cycle_start) = if dur <= 0.0 {
            if !self.fill_forwards {
                return None;
            }
            if self.indefinite {
                (0, 1.0_f64, None)
            } else {
                let (c, p) = frozen_iteration_progress(self.repeat_count);
                (c, p, None)
            }
        } else if self.indefinite {
            let (c, p, cs) = repeat_cycle_at(time, begin, elapsed, dur);
            (c, p, Some(cs))
        } else {
            let total = dur * self.repeat_count;
            let end = begin + total;
            if reached_finite_end(time, begin, elapsed, total, end) {
                if !self.fill_forwards {
                    return None;
                }
                let (c, p) = frozen_iteration_progress(self.repeat_count);
                (c, p, None)
            } else {
                let (c, p, cs) = repeat_cycle_at(time, begin, elapsed, dur);
                (c, p, Some(cs))
            }
        };

        let reversed = match direction {
            CssDirection::Normal => false,
            CssDirection::Reverse => true,
            CssDirection::Alternate => cycle_idx.rem_euclid(2) == 1,
            CssDirection::AlternateReverse => cycle_idx.rem_euclid(2) == 0,
        };
        let directed = if reversed { 1.0 - raw_cycle } else { raw_cycle };
        let cycle_map = active_cycle_start.map(|cs| (cs, dur, reversed));
        Some((directed.clamp(0.0, 1.0), cycle_map))
    }

    /// Evaluates CSS animation timing with full `fill-mode` (`forwards`/`backwards`/`both`) and `direction`.
    fn local_progress_directed(&self, time: f32, direction: CssDirection) -> Option<f64> {
        self.local_progress_directed_with_cycle(time, direction)
            .map(|(t, _)| t)
    }
}

fn format_smil_transform(kind: &str, value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.contains('(') {
        return trimmed.to_owned();
    }
    format!("{kind}({trimmed})")
}

// --- SMIL <animateMotion> path sampling -------------------------------------

fn format_motion_transform(x: f32, y: f32, tangent_deg: f32, rotate: MotionRotate) -> String {
    match rotate {
        MotionRotate::None => format!("translate({} {})", fmt_num(x), fmt_num(y)),
        MotionRotate::Auto => format!(
            "translate({} {}) rotate({})",
            fmt_num(x),
            fmt_num(y),
            fmt_num(tangent_deg)
        ),
        MotionRotate::AutoReverse => format!(
            "translate({} {}) rotate({})",
            fmt_num(x),
            fmt_num(y),
            fmt_num(tangent_deg + 180.0)
        ),
        MotionRotate::Angle(deg) => format!(
            "translate({} {}) rotate({})",
            fmt_num(x),
            fmt_num(y),
            fmt_num(deg)
        ),
    }
}

fn resolve_mpath_d_at(
    anim_node: Node<'_, '_>,
    time: f32,
    css: &CssStyleInfo,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    schedule: &SmilSchedule,
    view_box: [f32; 4],
) -> Option<String> {
    let mp = anim_node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "mpath")?;
    let id = mp
        .attribute("href")
        .or_else(|| mp.attribute(("http://www.w3.org/1999/xlink", "href")))
        .and_then(|h| h.trim().strip_prefix('#'))?;
    let path_node = anim_node
        .document()
        .descendants()
        .find(|n| n.is_element() && n.attribute("id") == Some(id))?;
    let tracks = smil_targets.get(&path_node.id())?;
    let base_d = smil_base_attr_value(path_node, "d", css);
    let mut contribs: Vec<SmilTransformContrib> = Vec::new();
    for &(doc_order, child) in tracks {
        if is_node_or_ancestor_discarded(child, time, smil_targets, schedule) {
            continue;
        }
        let Some(track) = parse_smil_track(child, schedule) else {
            continue;
        };
        if track.motion_path.is_some() || track.transform_type.is_some() || track.attr != "d" {
            continue;
        }
        if track.values.len() == 2 && track.values[0].is_empty() {
            if let Some((is_active, started_at, t)) = track.timing.eval_smil(time) {
                let prog = smil_segment_progress(&track, t);
                contribs.push(SmilTransformContrib {
                    is_active,
                    started_at,
                    doc_order,
                    additive_sum: false,
                    to_only_progress: Some(prog),
                    value: track.values[1].clone(),
                });
            }
        } else if let Some((is_active, started_at, value)) =
            evaluate_smil_track_timed(&track, time, Some(base_d.as_str()), view_box)
        {
            contribs.push(SmilTransformContrib {
                is_active,
                started_at,
                doc_order,
                additive_sum: track.additive_sum,
                to_only_progress: None,
                value,
            });
        }
    }
    if contribs.is_empty() {
        return None;
    }
    let resolved = resolve_smil_attr_contribs("d", &mut contribs, view_box, || base_d.clone());
    (!resolved.trim().is_empty()).then_some(resolved)
}

fn sample_motion_track_at(
    track: &SmilTrack,
    path_d: &str,
    t: f64,
) -> Option<(f32, f32, f32)> {
    let eff_t = eval_motion_progress(track, t);
    if track.key_points.is_empty() {
        match track.calc_mode {
            CalcMode::Discrete => sample_motion_path_discrete(path_d, eff_t),
            CalcMode::Linear | CalcMode::Spline => sample_motion_path_by_segment(path_d, eff_t),
            CalcMode::Paced => sample_motion_path_with_tangent(path_d, eff_t),
        }
    } else {
        sample_motion_path_with_tangent(path_d, eff_t)
    }
}

fn sample_motion_path_by_segment(path_d: &str, t: f32) -> Option<(f32, f32, f32)> {
    let mut cmd_segs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut sub_start = (0.0f32, 0.0f32);
    let mut last_c2: Option<(f32, f32)> = None;
    let mut last_q1: Option<(f32, f32)> = None;
    for seg in svgtypes::PathParser::from(path_d).flatten() {
        match seg {
            svgtypes::PathSegment::MoveTo { abs, x, y } => {
                cur = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                sub_start = cur;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::LineTo { abs, x, y } => {
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                cmd_segs.push(vec![cur, next]);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::HorizontalLineTo { abs, x } => {
                let next = (if abs { x as f32 } else { cur.0 + x as f32 }, cur.1);
                cmd_segs.push(vec![cur, next]);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::VerticalLineTo { abs, y } => {
                let next = (cur.0, if abs { y as f32 } else { cur.1 + y as f32 });
                cmd_segs.push(vec![cur, next]);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::Quadratic { abs, x1, y1, x, y } => {
                let c1 = if abs {
                    (x1 as f32, y1 as f32)
                } else {
                    (cur.0 + x1 as f32, cur.1 + y1 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = Vec::with_capacity(13);
                for k in 0..=12 {
                    let u = k as f32 / 12.0;
                    let om = 1.0 - u;
                    pts.push((
                        om * om * cur.0 + 2.0 * om * u * c1.0 + u * u * next.0,
                        om * om * cur.1 + 2.0 * om * u * c1.1 + u * u * next.1,
                    ));
                }
                cmd_segs.push(pts);
                cur = next;
                last_q1 = Some(c1);
                last_c2 = None;
            }
            svgtypes::PathSegment::SmoothQuadratic { abs, x, y } => {
                let c1 = match last_q1 {
                    Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                    None => cur,
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = Vec::with_capacity(13);
                for k in 0..=12 {
                    let u = k as f32 / 12.0;
                    let om = 1.0 - u;
                    pts.push((
                        om * om * cur.0 + 2.0 * om * u * c1.0 + u * u * next.0,
                        om * om * cur.1 + 2.0 * om * u * c1.1 + u * u * next.1,
                    ));
                }
                cmd_segs.push(pts);
                cur = next;
                last_q1 = Some(c1);
                last_c2 = None;
            }
            svgtypes::PathSegment::CurveTo {
                abs,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c1 = if abs {
                    (x1 as f32, y1 as f32)
                } else {
                    (cur.0 + x1 as f32, cur.1 + y1 as f32)
                };
                let c2 = if abs {
                    (x2 as f32, y2 as f32)
                } else {
                    (cur.0 + x2 as f32, cur.1 + y2 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = Vec::with_capacity(13);
                for k in 0..=12 {
                    let u = k as f32 / 12.0;
                    let om = 1.0 - u;
                    pts.push((
                        om * om * om * cur.0
                            + 3.0 * om * om * u * c1.0
                            + 3.0 * om * u * u * c2.0
                            + u * u * u * next.0,
                        om * om * om * cur.1
                            + 3.0 * om * om * u * c1.1
                            + 3.0 * om * u * u * c2.1
                            + u * u * u * next.1,
                    ));
                }
                cmd_segs.push(pts);
                cur = next;
                last_c2 = Some(c2);
                last_q1 = None;
            }
            svgtypes::PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                let c1 = match last_c2 {
                    Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                    None => cur,
                };
                let c2 = if abs {
                    (x2 as f32, y2 as f32)
                } else {
                    (cur.0 + x2 as f32, cur.1 + y2 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = Vec::with_capacity(13);
                for k in 0..=12 {
                    let u = k as f32 / 12.0;
                    let om = 1.0 - u;
                    pts.push((
                        om * om * om * cur.0
                            + 3.0 * om * om * u * c1.0
                            + 3.0 * om * u * u * c2.0
                            + u * u * u * next.0,
                        om * om * om * cur.1
                            + 3.0 * om * om * u * c1.1
                            + 3.0 * om * u * u * c2.1
                            + u * u * u * next.1,
                    ));
                }
                cmd_segs.push(pts);
                cur = next;
                last_c2 = Some(c2);
                last_q1 = None;
            }
            svgtypes::PathSegment::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
            } => {
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = vec![cur];
                push_arc(
                    &mut pts,
                    cur,
                    rx as f32,
                    ry as f32,
                    x_axis_rotation as f32,
                    large_arc,
                    sweep,
                    next,
                );
                if pts.len() >= 2 {
                    cmd_segs.push(pts);
                }
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::ClosePath { .. } => {
                if (sub_start.0 - cur.0).d_hypot(sub_start.1 - cur.1) > 1e-6 {
                    cmd_segs.push(vec![cur, sub_start]);
                }
                cur = sub_start;
                last_c2 = None;
                last_q1 = None;
            }
        }
    }
    if cmd_segs.is_empty() {
        return sample_motion_path_with_tangent(path_d, t);
    }
    let n = cmd_segs.len();
    let scaled = t.clamp(0.0, 1.0) * n as f32;
    let (seg_idx, local_t) = if scaled >= n as f32 {
        (n - 1, 1.0_f32)
    } else {
        let idx = (scaled.floor() as usize).min(n - 1);
        (idx, (scaled - idx as f32).clamp(0.0, 1.0))
    };
    let pts = &cmd_segs[seg_idx];
    let mut sub_segs: Vec<((f32, f32), (f32, f32), f32)> = Vec::new();
    let mut total = 0.0_f32;
    for w in pts.windows(2) {
        let len = (w[1].0 - w[0].0).d_hypot(w[1].1 - w[0].1);
        if len > 1e-6 {
            total += len;
            sub_segs.push((w[0], w[1], len));
        }
    }
    if sub_segs.is_empty() || total <= 1e-6 {
        let p = *pts.first()?;
        return Some((p.0, p.1, 0.0));
    }
    let target = local_t * total;
    let mut acc = 0.0_f32;
    for &((x0, y0), (x1, y1), seg_len) in &sub_segs {
        if acc + seg_len >= target - 1e-6 {
            let f = ((target - acc) / seg_len).clamp(0.0, 1.0);
            let deg = (y1 - y0).d_atan2(x1 - x0).to_degrees();
            return Some((x0 + (x1 - x0) * f, y0 + (y1 - y0) * f, deg));
        }
        acc += seg_len;
    }
    sub_segs.last().map(|&((x0, y0), (x1, y1), _)| {
        let deg = (y1 - y0).d_atan2(x1 - x0).to_degrees();
        (x1, y1, deg)
    })
}

fn sample_motion_path(path_d: &str, t: f32) -> Option<(f32, f32)> {
    sample_motion_path_with_tangent(path_d, t).map(|(x, y, _)| (x, y))
}

fn sample_motion_path_with_tangent(path_d: &str, t: f32) -> Option<(f32, f32, f32)> {
    let subpaths = flatten_svg_subpaths(path_d);
    let mut segments: Vec<((f32, f32), (f32, f32), f32)> = Vec::new();
    let mut total = 0.0_f32;
    for sub in &subpaths {
        for w in sub.windows(2) {
            let dx = w[1].0 - w[0].0;
            let dy = w[1].1 - w[0].1;
            let seg_len = dx.d_hypot(dy);
            if seg_len > 1e-6 {
                total += seg_len;
                segments.push((w[0], w[1], seg_len));
            }
        }
    }
    if segments.is_empty() || total <= 1e-5 {
        return subpaths
            .iter()
            .find_map(|sub| sub.first().copied())
            .map(|(x, y)| (x, y, 0.0));
    }

    let target = t.clamp(0.0, 1.0) * total;
    let mut acc = 0.0_f32;
    for &((x0, y0), (x1, y1), seg_len) in &segments {
        if acc + seg_len > target + 1e-6 {
            let f = ((target - acc) / seg_len).clamp(0.0, 1.0);
            let deg = (y1 - y0).d_atan2(x1 - x0).to_degrees();
            return Some((x0 + (x1 - x0) * f, y0 + (y1 - y0) * f, deg));
        }
        acc += seg_len;
    }
    segments.last().map(|&((x0, y0), (x1, y1), _)| {
        let deg = (y1 - y0).d_atan2(x1 - x0).to_degrees();
        (x1, y1, deg)
    })
}

fn sample_motion_path_discrete(path_d: &str, t: f32) -> Option<(f32, f32, f32)> {
    fn tangent_deg(from: (f32, f32), to: (f32, f32)) -> Option<f32> {
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        ((dx * dx + dy * dy) > 1e-12).then(|| dy.d_atan2(dx).to_degrees())
    }
    fn push_anchor(
        anchors: &mut Vec<((f32, f32), f32)>,
        pt: (f32, f32),
        start_deg: Option<f32>,
        end_deg: Option<f32>,
    ) {
        if let Some(last) = anchors.last_mut()
            && let Some(sd) = start_deg
        {
            last.1 = sd;
        }
        let deg = end_deg
            .or(start_deg)
            .or_else(|| anchors.last().map(|a| a.1))
            .unwrap_or(0.0);
        anchors.push((pt, deg));
    }
    let mut anchors: Vec<((f32, f32), f32)> = Vec::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut sub_start = (0.0f32, 0.0f32);
    let mut last_c2: Option<(f32, f32)> = None;
    let mut last_q1: Option<(f32, f32)> = None;
    for seg in svgtypes::PathParser::from(path_d).flatten() {
        match seg {
            svgtypes::PathSegment::MoveTo { abs, x, y } => {
                let nx = if abs { x as f32 } else { cur.0 + x as f32 };
                let ny = if abs { y as f32 } else { cur.1 + y as f32 };
                cur = (nx, ny);
                sub_start = cur;
                let prev = anchors.last().map(|a| a.0);
                let d = prev.and_then(|p| tangent_deg(p, cur));
                push_anchor(&mut anchors, cur, None, d);
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::LineTo { abs, x, y } => {
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let d = tangent_deg(cur, next);
                push_anchor(&mut anchors, next, d, d);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::HorizontalLineTo { abs, x } => {
                let next = (if abs { x as f32 } else { cur.0 + x as f32 }, cur.1);
                let d = tangent_deg(cur, next);
                push_anchor(&mut anchors, next, d, d);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::VerticalLineTo { abs, y } => {
                let next = (cur.0, if abs { y as f32 } else { cur.1 + y as f32 });
                let d = tangent_deg(cur, next);
                push_anchor(&mut anchors, next, d, d);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::Quadratic { abs, x1, y1, x, y } => {
                let c1 = if abs {
                    (x1 as f32, y1 as f32)
                } else {
                    (cur.0 + x1 as f32, cur.1 + y1 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let sd = tangent_deg(cur, c1).or_else(|| tangent_deg(cur, next));
                let ed = tangent_deg(c1, next).or_else(|| tangent_deg(cur, next));
                push_anchor(&mut anchors, next, sd, ed);
                cur = next;
                last_q1 = Some(c1);
                last_c2 = None;
            }
            svgtypes::PathSegment::SmoothQuadratic { abs, x, y } => {
                let c1 = match last_q1 {
                    Some(q) => (2.0 * cur.0 - q.0, 2.0 * cur.1 - q.1),
                    None => cur,
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let sd = tangent_deg(cur, c1).or_else(|| tangent_deg(cur, next));
                let ed = tangent_deg(c1, next).or_else(|| tangent_deg(cur, next));
                push_anchor(&mut anchors, next, sd, ed);
                cur = next;
                last_q1 = Some(c1);
                last_c2 = None;
            }
            svgtypes::PathSegment::CurveTo {
                abs,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c1 = if abs {
                    (x1 as f32, y1 as f32)
                } else {
                    (cur.0 + x1 as f32, cur.1 + y1 as f32)
                };
                let c2 = if abs {
                    (x2 as f32, y2 as f32)
                } else {
                    (cur.0 + x2 as f32, cur.1 + y2 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let sd = tangent_deg(cur, c1)
                    .or_else(|| tangent_deg(cur, c2))
                    .or_else(|| tangent_deg(cur, next));
                let ed = tangent_deg(c2, next)
                    .or_else(|| tangent_deg(c1, next))
                    .or_else(|| tangent_deg(cur, next));
                push_anchor(&mut anchors, next, sd, ed);
                cur = next;
                last_c2 = Some(c2);
                last_q1 = None;
            }
            svgtypes::PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                let c1 = match last_c2 {
                    Some(c) => (2.0 * cur.0 - c.0, 2.0 * cur.1 - c.1),
                    None => cur,
                };
                let c2 = if abs {
                    (x2 as f32, y2 as f32)
                } else {
                    (cur.0 + x2 as f32, cur.1 + y2 as f32)
                };
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let sd = tangent_deg(cur, c1)
                    .or_else(|| tangent_deg(cur, c2))
                    .or_else(|| tangent_deg(cur, next));
                let ed = tangent_deg(c2, next)
                    .or_else(|| tangent_deg(c1, next))
                    .or_else(|| tangent_deg(cur, next));
                push_anchor(&mut anchors, next, sd, ed);
                cur = next;
                last_c2 = Some(c2);
                last_q1 = None;
            }
            svgtypes::PathSegment::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
            } => {
                let next = if abs {
                    (x as f32, y as f32)
                } else {
                    (cur.0 + x as f32, cur.1 + y as f32)
                };
                let mut pts = vec![cur];
                push_arc(
                    &mut pts,
                    cur,
                    rx as f32,
                    ry as f32,
                    x_axis_rotation as f32,
                    large_arc,
                    sweep,
                    next,
                );
                let sd = pts
                    .get(1)
                    .and_then(|&p1| tangent_deg(cur, p1))
                    .or_else(|| tangent_deg(cur, next));
                let ed = pts
                    .len()
                    .checked_sub(2)
                    .and_then(|k| tangent_deg(pts[k], next))
                    .or_else(|| tangent_deg(cur, next));
                push_anchor(&mut anchors, next, sd, ed);
                cur = next;
                last_c2 = None;
                last_q1 = None;
            }
            svgtypes::PathSegment::ClosePath { .. } => {
                if (sub_start.0 - cur.0).d_hypot(sub_start.1 - cur.1) > 1e-6 {
                    let d = tangent_deg(cur, sub_start);
                    push_anchor(&mut anchors, sub_start, d, d);
                }
                cur = sub_start;
                last_c2 = None;
                last_q1 = None;
            }
        }
    }
    if anchors.is_empty() {
        return sample_motion_path_with_tangent(path_d, if t >= 1.0 - 1e-6 { 1.0 } else { 0.0 });
    }
    let n = anchors.len();
    let idx = if t >= 1.0 - 1e-6 {
        n - 1
    } else {
        ((t.clamp(0.0, 1.0) * n as f32).floor() as usize).min(n - 1)
    };
    let ((x, y), deg) = anchors[idx];
    Some((x, y, deg))
}

fn svg_path_length(d: &str) -> f32 {
    let mut total = 0.0_f32;
    for sub in flatten_svg_subpaths(d) {
        for w in sub.windows(2) {
            let dx = w[1].0 - w[0].0;
            let dy = w[1].1 - w[0].1;
            total += dx.d_hypot(dy);
        }
    }
    total
}

fn flatten_svg_subpaths(d: &str) -> Vec<Vec<(f32, f32)>> {
    flatten_svg_subpaths_with_closed(d)
        .into_iter()
        .map(|(pts, _)| pts)
        .collect()
}

fn flatten_svg_subpaths_with_closed(d: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut subpaths: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let mut out: Vec<(f32, f32)> = Vec::new();
    let bytes = d.as_bytes();
    let mut pos = 0;
    let mut cmd: u8 = 0;
    let mut cur = (0.0_f32, 0.0_f32);
    let mut start = (0.0_f32, 0.0_f32);
    let mut last_cubic_ctrl: Option<(f32, f32)> = None;
    let mut last_quad_ctrl: Option<(f32, f32)> = None;

    let skip_sep = |p: &mut usize| {
        while *p < bytes.len() && matches!(bytes[*p], b' ' | b'\t' | b'\n' | b'\r' | b',') {
            *p += 1;
        }
    };

    let read_num = |p: &mut usize| -> Option<f32> {
        skip_sep(p);
        if *p >= bytes.len() {
            return None;
        }
        let s = *p;
        if matches!(bytes[*p], b'+' | b'-') {
            *p += 1;
        }
        let mut has_dot = false;
        let mut has_exp = false;
        while *p < bytes.len() {
            match bytes[*p] {
                b'0'..=b'9' => *p += 1,
                b'.' if !has_dot && !has_exp => {
                    has_dot = true;
                    *p += 1;
                }
                b'e' | b'E' if !has_exp => {
                    has_exp = true;
                    *p += 1;
                    if *p < bytes.len() && matches!(bytes[*p], b'+' | b'-') {
                        *p += 1;
                    }
                }
                _ => break,
            }
        }
        if *p == s {
            return None;
        }
        d[s..*p].parse::<f32>().ok()
    };

    let read_flag = |p: &mut usize| -> Option<bool> {
        skip_sep(p);
        if *p >= bytes.len() {
            return None;
        }
        match bytes[*p] {
            b'0' => {
                *p += 1;
                Some(false)
            }
            b'1' => {
                *p += 1;
                Some(true)
            }
            _ => None,
        }
    };

    while pos < bytes.len() {
        skip_sep(&mut pos);
        if pos >= bytes.len() {
            break;
        }
        let iter_start = pos;
        if bytes[pos].is_ascii_alphabetic() {
            cmd = bytes[pos];
            pos += 1;
        } else if cmd == 0 {
            // Trailing numeric or malformed data without an active command: stop safely.
            break;
        }
        if !matches!(cmd, b'M' | b'm' | b'Z' | b'z') && out.is_empty() {
            out.push(cur);
        }
        match cmd {
            b'M' | b'm' => {
                let Some(x) = read_num(&mut pos) else { break };
                let Some(y) = read_num(&mut pos) else { break };
                cur = if cmd == b'm' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                start = cur;
                if !out.is_empty() {
                    subpaths.push((std::mem::take(&mut out), false));
                }
                out.push(cur);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'L' | b'l' => {
                let Some(x) = read_num(&mut pos) else { break };
                let Some(y) = read_num(&mut pos) else { break };
                cur = if cmd == b'l' { (cur.0 + x, cur.1 + y) } else { (x, y) };
                out.push(cur);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'H' | b'h' => {
                let Some(x) = read_num(&mut pos) else { break };
                cur.0 = if cmd == b'h' { cur.0 + x } else { x };
                out.push(cur);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'V' | b'v' => {
                let Some(y) = read_num(&mut pos) else { break };
                cur.1 = if cmd == b'v' { cur.1 + y } else { y };
                out.push(cur);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'C' | b'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                ) else {
                    break;
                };
                let (p1, p2, p3) = if cmd == b'c' {
                    ((cur.0 + x1, cur.1 + y1), (cur.0 + x2, cur.1 + y2), (cur.0 + x, cur.1 + y))
                } else {
                    ((x1, y1), (x2, y2), (x, y))
                };
                push_cubic(&mut out, cur, p1, p2, p3);
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
                cur = p3;
            }
            b'S' | b's' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                ) else {
                    break;
                };
                let p1 = match last_cubic_ctrl {
                    Some((lx, ly)) => (2.0 * cur.0 - lx, 2.0 * cur.1 - ly),
                    None => cur,
                };
                let (p2, p3) = if cmd == b's' {
                    ((cur.0 + x2, cur.1 + y2), (cur.0 + x, cur.1 + y))
                } else {
                    ((x2, y2), (x, y))
                };
                push_cubic(&mut out, cur, p1, p2, p3);
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
                cur = p3;
            }
            b'Q' | b'q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                ) else {
                    break;
                };
                let (p1, p2) = if cmd == b'q' {
                    ((cur.0 + x1, cur.1 + y1), (cur.0 + x, cur.1 + y))
                } else {
                    ((x1, y1), (x, y))
                };
                push_quad(&mut out, cur, p1, p2);
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
                cur = p2;
            }
            b'T' | b't' => {
                let (Some(x), Some(y)) = (read_num(&mut pos), read_num(&mut pos)) else {
                    break;
                };
                let p1 = match last_quad_ctrl {
                    Some((lx, ly)) => (2.0 * cur.0 - lx, 2.0 * cur.1 - ly),
                    None => cur,
                };
                let p2 = if cmd == b't' {
                    (cur.0 + x, cur.1 + y)
                } else {
                    (x, y)
                };
                push_quad(&mut out, cur, p1, p2);
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
                cur = p2;
            }
            b'A' | b'a' => {
                let (Some(rx), Some(ry), Some(rot), Some(large_arc), Some(sweep), Some(x), Some(y)) = (
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                    read_flag(&mut pos),
                    read_flag(&mut pos),
                    read_num(&mut pos),
                    read_num(&mut pos),
                ) else {
                    break;
                };
                let end = if cmd == b'a' {
                    (cur.0 + x, cur.1 + y)
                } else {
                    (x, y)
                };
                push_arc(&mut out, cur, rx, ry, rot, large_arc, sweep, end);
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                cur = end;
            }
            b'Z' | b'z' => {
                if !out.is_empty() {
                    if (cur.0 - start.0).abs() > 1e-4 || (cur.1 - start.1).abs() > 1e-4 {
                        out.push(start);
                    }
                    subpaths.push((std::mem::take(&mut out), true));
                }
                cur = start;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                // Require an explicit new command after subpath close.
                cmd = 0;
            }
            _ => {
                break;
            }
        }
        if pos == iter_start {
            break;
        }
    }
    if !out.is_empty() {
        subpaths.push((out, false));
    }
    subpaths
}

fn attr_or_override<'a>(
    node: Node<'a, 'a>,
    overrides: &'a HashMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    overrides.get(name).map(String::as_str).or_else(|| node.attribute(name))
}

fn ellipse_perimeter(rx: f32, ry: f32) -> f32 {
    let a = rx.abs();
    let b = ry.abs();
    if a <= 0.0 || b <= 0.0 {
        return 0.0;
    }
    if (a - b).abs() < 1e-5 {
        return std::f32::consts::TAU * a;
    }
    // Ramanujan's second approximation (accurate to < 0.0005% for all aspect ratios).
    let h = ((a - b) * (a - b)) / ((a + b) * (a + b));
    std::f32::consts::PI * (a + b) * (1.0 + (3.0 * h) / (10.0 + (4.0 - 3.0 * h).sqrt()))
}

fn parse_svg_coord_value(raw: &str, ref_len: Option<f32>, allow_negative: bool) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = if let Some(pct) = trimmed.strip_suffix('%') {
        let p = pct.trim().parse::<f32>().ok()?;
        let base = ref_len?;
        if !p.is_finite() || !base.is_finite() || base <= 0.0 {
            return None;
        }
        (p / 100.0) * base
    } else {
        parse_css_abs_length_px(trimmed)?
    };
    if !val.is_finite() || (!allow_negative && val < 0.0) {
        return None;
    }
    Some(val)
}

fn resolve_svg_coord_attr(
    node: Node<'_, '_>,
    overrides: &HashMap<String, String>,
    name: &str,
    ref_len: Option<f32>,
    allow_negative: bool,
    default_when_absent: Option<f32>,
) -> Option<f32> {
    match attr_or_override(node, overrides, name) {
        Some(raw) => parse_svg_coord_value(raw, ref_len, allow_negative),
        None => default_when_absent,
    }
}

fn element_geometric_length(
    node: Node<'_, '_>,
    overrides: &HashMap<String, String>,
    view_box: Option<[f32; 4]>,
) -> Option<f32> {
    let vb_w = view_box.map(|vb| vb[2]);
    let vb_h = view_box.map(|vb| vb[3]);
    let vb_diag = view_box.map(|vb| vb[2].d_hypot(vb[3]) / std::f32::consts::SQRT_2);
    let len = match node.tag_name().name() {
        "path" => svg_path_length(attr_or_override(node, overrides, "d")?),
        "line" => {
            let x1 = resolve_svg_coord_attr(node, overrides, "x1", vb_w, true, Some(0.0))?;
            let y1 = resolve_svg_coord_attr(node, overrides, "y1", vb_h, true, Some(0.0))?;
            let x2 = resolve_svg_coord_attr(node, overrides, "x2", vb_w, true, Some(0.0))?;
            let y2 = resolve_svg_coord_attr(node, overrides, "y2", vb_h, true, Some(0.0))?;
            (x2 - x1).d_hypot(y2 - y1)
        }
        "circle" => {
            let r = resolve_svg_coord_attr(node, overrides, "r", vb_diag, false, Some(0.0))?;
            std::f32::consts::TAU * r
        }
        "ellipse" => {
            let rx = resolve_svg_coord_attr(node, overrides, "rx", vb_w, false, None)?;
            let ry = resolve_svg_coord_attr(node, overrides, "ry", vb_h, false, None)?;
            ellipse_perimeter(rx, ry)
        }
        "rect" => {
            let w = resolve_svg_coord_attr(node, overrides, "width", vb_w, false, None)?;
            let h = resolve_svg_coord_attr(node, overrides, "height", vb_h, false, None)?;
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let rx_raw = match attr_or_override(node, overrides, "rx") {
                Some(raw) => Some(parse_svg_coord_value(raw, vb_w, false)?),
                None => None,
            };
            let ry_raw = match attr_or_override(node, overrides, "ry") {
                Some(raw) => Some(parse_svg_coord_value(raw, vb_h, false)?),
                None => None,
            };
            let mut rx = rx_raw.or(ry_raw).unwrap_or(0.0).clamp(0.0, w * 0.5);
            let mut ry = ry_raw.or(rx_raw).unwrap_or(0.0).clamp(0.0, h * 0.5);
            if rx == 0.0 || ry == 0.0 {
                rx = 0.0;
                ry = 0.0;
            }
            2.0 * (w - 2.0 * rx) + 2.0 * (h - 2.0 * ry) + ellipse_perimeter(rx, ry)
        }
        "polyline" | "polygon" => {
            let pts = parse_number_list(attr_or_override(node, overrides, "points")?);
            if pts.len() < 4 {
                return None;
            }
            let mut total = 0.0_f32;
            let count = pts.len() / 2;
            for i in 1..count {
                total += (pts[i * 2] - pts[(i - 1) * 2]).d_hypot(pts[i * 2 + 1] - pts[(i - 1) * 2 + 1]);
            }
            if node.tag_name().name() == "polygon" && count >= 2 {
                total += (pts[0] - pts[(count - 1) * 2]).d_hypot(pts[1] - pts[(count - 1) * 2 + 1]);
            }
            total
        }
        _ => return None,
    };
    (len.is_finite() && len > 1e-5).then_some(len)
}

fn has_dash_property(
    node: Node<'_, '_>,
    overrides: &HashMap<String, String>,
    has_resolved_dash: bool,
) -> bool {
    if has_resolved_dash
        || overrides.contains_key("stroke-dasharray")
        || overrides.contains_key("stroke-dashoffset")
        || node.attribute("stroke-dasharray").is_some()
        || node.attribute("stroke-dashoffset").is_some()
    {
        return true;
    }
    node.attribute("style").is_some_and(|style| {
        parse_css_decls(style).iter().any(|d| {
            d.name.eq_ignore_ascii_case("stroke-dasharray")
                || d.name.eq_ignore_ascii_case("stroke-dashoffset")
        })
    })
}

fn path_length_dash_scale(
    node: Node<'_, '_>,
    overrides: &HashMap<String, String>,
    has_resolved_dash: bool,
    view_box: Option<[f32; 4]>,
) -> Option<f32> {
    let raw_pl = attr_or_override(node, overrides, "pathLength")?;
    let pl: f32 = raw_pl.trim().parse().ok()?;
    if !pl.is_finite() || pl <= 0.0 || !has_dash_property(node, overrides, has_resolved_dash) {
        return None;
    }
    let actual_len = element_geometric_length(node, overrides, view_box)?;
    Some(actual_len / pl)
}

fn parse_css_abs_length_px(token: &str) -> Option<f32> {
    let s = token.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((v, _)) = crate::css::eval_css_calc_px(s, None) {
        return Some(v);
    }
    let bytes = s.as_bytes();
    let mut unit_start = bytes.len();
    while unit_start > 0 && bytes[unit_start - 1].is_ascii_alphabetic() {
        unit_start -= 1;
    }
    let (num_str, unit) = s.split_at(unit_start);
    let num: f32 = num_str.trim().parse().ok()?;
    if !num.is_finite() {
        return None;
    }
    let factor = if unit.is_empty() || unit.eq_ignore_ascii_case("px") {
        1.0_f32
    } else if unit.eq_ignore_ascii_case("pt") {
        96.0 / 72.0
    } else if unit.eq_ignore_ascii_case("pc") {
        16.0
    } else if unit.eq_ignore_ascii_case("in") {
        96.0
    } else if unit.eq_ignore_ascii_case("cm") {
        96.0 / 2.54
    } else if unit.eq_ignore_ascii_case("mm") {
        96.0 / 25.4
    } else if unit.eq_ignore_ascii_case("q") {
        96.0 / 101.6
    } else {
        return None;
    };
    let px = num * factor;
    px.is_finite().then_some(px)
}

fn is_percent_only_dash_list(s: &str) -> bool {
    let mut any = false;
    for tok in s.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        any = true;
        let Some(pct) = tok.strip_suffix('%') else {
            return false;
        };
        if pct.trim().parse::<f32>().ok().is_none_or(|v| !v.is_finite()) {
            return false;
        }
    }
    any
}

fn can_scale_effective_dashes(eff_da: Option<&str>, eff_do: Option<&str>, scale: f32) -> bool {
    let da_ok = match eff_da.map(str::trim) {
        None | Some("") => true,
        Some(v) if v.eq_ignore_ascii_case("none") || is_percent_only_dash_list(v) => true,
        Some(v) => scale_dash_array_value(v, scale).is_some(),
    };
    let do_ok = match eff_do.map(str::trim) {
        None | Some("") => true,
        Some(v) if is_percent_only_dash_list(v) => true,
        Some(v) => scale_dash_offset_value(v, scale).is_some(),
    };
    da_ok && do_ok
}

fn scale_dash_array_value(raw: &str, scale: f32) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("inherit")
    {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut changed = false;
    for token in trimmed.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if token.is_empty() {
            continue;
        }
        if let Some(pct) = token.strip_suffix('%') {
            if pct.trim().parse::<f32>().ok().is_some_and(f32::is_finite) {
                parts.push(token.to_owned());
                continue;
            }
            return None;
        }
        {
            let px = parse_css_abs_length_px(token)?;
            let scaled = px * scale;
            let formatted = fmt_viewbox_num(scaled);
            // R38-09: Refuse to collapse a strictly positive dash into `0` (which turns
            // an all-positive dasharray into an all-zero solid stroke in SVG).
            if px > 0.0 && formatted.parse::<f32>().ok().is_none_or(|v| v <= 0.0) {
                return None;
            }
            parts.push(formatted);
            changed = true;
        }
    }
    changed.then(|| parts.join(" "))
}

fn scale_dash_offset_value(raw: &str, scale: f32) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") || trimmed.ends_with('%') {
        return None;
    }
    let px = parse_css_abs_length_px(trimmed)?;
    let scaled = px * scale;
    let formatted = fmt_viewbox_num(scaled);
    if px != 0.0 && formatted.parse::<f32>().ok().is_none_or(|v| v == 0.0) {
        return None;
    }
    Some(formatted)
}

fn scale_animated_dash_overrides(overrides: &mut HashMap<String, String>, scale: f32) {
    if let Some(da) = overrides.get("stroke-dasharray").cloned()
        && let Some(scaled) = scale_dash_array_value(&da, scale)
    {
        overrides.insert("stroke-dasharray".to_owned(), scaled);
    }
    if let Some(doff) = overrides.get("stroke-dashoffset").cloned()
        && let Some(scaled) = scale_dash_offset_value(&doff, scale)
    {
        overrides.insert("stroke-dashoffset".to_owned(), scaled);
    }
}

fn apply_path_length_scale_to_overrides(
    node: Node<'_, '_>,
    overrides: &mut HashMap<String, String>,
    scale: f32,
) {
    let da_src = overrides
        .get("stroke-dasharray")
        .cloned()
        .or_else(|| node.attribute("stroke-dasharray").map(str::to_owned));
    if let Some(da) = da_src
        && let Some(scaled) = scale_dash_array_value(&da, scale)
    {
        overrides.insert("stroke-dasharray".to_owned(), scaled);
    }
    let do_src = overrides
        .get("stroke-dashoffset")
        .cloned()
        .or_else(|| node.attribute("stroke-dashoffset").map(str::to_owned));
    if let Some(doff) = do_src
        && let Some(scaled) = scale_dash_offset_value(&doff, scale)
    {
        overrides.insert("stroke-dashoffset".to_owned(), scaled);
    }
}

fn rewrite_inline_style_dashes(
    style: &str,
    scale: Option<f32>,
    replace_dasharray: bool,
    replace_dashoffset: bool,
) -> String {
    let mut decls: Vec<String> = Vec::new();
    for decl in parse_css_decls(style) {
        let p = decl.name.as_str();
        if p == "stroke-dasharray" {
            if replace_dasharray {
                continue;
            }
            if let Some(s) = scale {
                let clean_val = strip_css_comments_preserve_quotes(decl.value);
                let suffix = if decl.important { " !important" } else { "" };
                if let Some(scaled) = scale_dash_array_value(clean_val.trim(), s) {
                    decls.push(format!("{p}:{scaled}{suffix}"));
                    continue;
                }
            }
        } else if p == "stroke-dashoffset" {
            if replace_dashoffset {
                continue;
            }
            if let Some(s) = scale {
                let clean_val = strip_css_comments_preserve_quotes(decl.value);
                let suffix = if decl.important { " !important" } else { "" };
                if let Some(scaled) = scale_dash_offset_value(clean_val.trim(), s) {
                    decls.push(format!("{p}:{scaled}{suffix}"));
                    continue;
                }
            }
        }
        decls.push(decl.raw.to_owned());
    }
    decls.join(";")
}

fn child_reliable_view_box(
    node: Node<'_, '_>,
    parent_vb: Option<[f32; 4]>,
    overrides: Option<&HashMap<String, String>>,
) -> Option<[f32; 4]> {
    let tag = node.tag_name().name();
    if matches!(tag, "symbol" | "pattern" | "marker") {
        // `<symbol>` percentage lengths resolve against each `<use>` instance's viewport in
        // `usvg 0.48.1`; `<pattern>`/`<marker>` also depend on their referencing context.
        return None;
    }
    if tag != "svg" {
        return parent_vb;
    }
    let attr = |k: &str| {
        overrides
            .and_then(|ov| ov.get(k).map(String::as_str))
            .or_else(|| node.attribute(k))
    };
    if let Some(vb) = attr("viewBox") {
        match parse_strict_viewbox_str(vb) {
            ParsedViewBox::Valid(v) => return Some(v),
            ParsedViewBox::ZeroDisabled => return None,
            ParsedViewBox::Missing | ParsedViewBox::Invalid => {}
        }
    }
    let pw = parent_vb.map(|vb| vb[2]);
    let ph = parent_vb.map(|vb| vb[3]);
    let w = match attr("width") {
        Some(raw) => parse_svg_coord_value(raw, pw, false)?,
        None => pw?,
    };
    let h = match attr("height") {
        Some(raw) => parse_svg_coord_value(raw, ph, false)?,
        None => ph?,
    };
    (w > 0.0 && h > 0.0).then_some([0.0, 0.0, w, h])
}

fn inline_style_declares_prop(node: Node<'_, '_>, prop: &str) -> bool {
    node.attribute("style").is_some_and(|style| {
        parse_css_decls(style)
            .iter()
            .any(|d| d.name.eq_ignore_ascii_case(prop))
    })
}

fn scan_static_path_length_rewrite(
    node: Node<'_, '_>,
    dash_rules: &[crate::svg::DashCssRule],
    parent_vb: Option<[f32; 4]>,
    empty_overrides: &HashMap<String, String>,
    needs_rewrite: &mut bool,
    strip_dash_important: &mut bool,
) {
    let node_vb = child_reliable_view_box(node, parent_vb, None);
    let rd = crate::svg::resolve_node_dash_props(node, dash_rules);
    let has_dash = rd.dasharray.is_some() || rd.dashoffset.is_some();
    if path_length_dash_scale(node, empty_overrides, has_dash, node_vb).is_some_and(|scale| {
        can_scale_effective_dashes(
            rd.dasharray.map(|(v, _)| v),
            rd.dashoffset.map(|(v, _)| v),
            scale,
        )
    }) {
        *needs_rewrite = true;
        if rd.has_css_important {
            *strip_dash_important = true;
        }
    }
    for child in node.children().filter(|c| c.is_element()) {
        scan_static_path_length_rewrite(
            child,
            dash_rules,
            node_vb,
            empty_overrides,
            needs_rewrite,
            strip_dash_important,
        );
    }
}

/// Converts `pathLength`-normalized `stroke-dasharray` / `stroke-dashoffset` attributes
/// in static SVG markup into user-space geometric lengths and removes `pathLength`,
/// matching native `usvg 0.48.1` and Web renderers identically.
#[allow(dead_code)]
pub(crate) fn resolve_path_length_dashes(markup: &str) -> std::borrow::Cow<'_, str> {
    const NEEDLE: &[u8] = b"pathlength";
    if !markup
        .as_bytes()
        .windows(NEEDLE.len())
        .any(|w| w.eq_ignore_ascii_case(NEEDLE))
    {
        return std::borrow::Cow::Borrowed(markup);
    }
    let resolved_var = crate::svg::resolve_css_var_fallbacks(markup);
    let Ok(doc) = Document::parse(resolved_var.as_ref()) else {
        return std::borrow::Cow::Borrowed(markup);
    };
    let pl_attr_css = crate::svg::parse_path_length_attr_css(&doc);
    if pl_attr_css
        .as_ref()
        .is_some_and(|c| c.has_style_attr_selector || c.has_unsafe_path_length_selector)
    {
        return std::borrow::Cow::Borrowed(markup);
    }
    let dash_rules = crate::svg::parse_dash_css_rules(&doc);
    let empty_overrides = HashMap::new();
    let mut needs_rewrite = false;
    let mut strip_dash_important = false;
    scan_static_path_length_rewrite(
        doc.root_element(),
        &dash_rules,
        None,
        &empty_overrides,
        &mut needs_rewrite,
        &mut strip_dash_important,
    );
    if !needs_rewrite {
        return std::borrow::Cow::Borrowed(markup);
    }
    let mut out = String::with_capacity(resolved_var.len() + 64);
    emit_static_with_resolved_path_length(
        doc.root_element(),
        &dash_rules,
        pl_attr_css.as_ref(),
        strip_dash_important,
        None,
        true,
        &mut out,
    );
    std::borrow::Cow::Owned(out)
}

#[allow(clippy::too_many_arguments)]
fn emit_static_with_resolved_path_length(
    node: Node<'_, '_>,
    dash_rules: &[crate::svg::DashCssRule],
    pl_attr_css: Option<&crate::svg::PathLengthAttrCss>,
    strip_dash_important: bool,
    parent_vb: Option<[f32; 4]>,
    is_root: bool,
    out: &mut String,
) {
    let node_vb = child_reliable_view_box(node, parent_vb, None);
    let mut overrides = HashMap::new();
    let resolved_dash = crate::svg::resolve_node_dash_props(node, dash_rules);
    let has_dash = resolved_dash.dasharray.is_some() || resolved_dash.dashoffset.is_some();
    let scale = path_length_dash_scale(node, &overrides, has_dash, node_vb).filter(|&s| {
        can_scale_effective_dashes(
            resolved_dash.dasharray.map(|(v, _)| v),
            resolved_dash.dashoffset.map(|(v, _)| v),
            s,
        )
    });
    let keep_xml_dash_attrs = pl_attr_css.is_some_and(|c| c.has_dash_attr_selector);
    let has_pl_selector = pl_attr_css.is_some_and(|c| c.has_path_length_selector);
    let pl_dep_styles: Vec<String> = if let Some(attr_css) = pl_attr_css {
        crate::svg::resolve_path_length_dependent_styles(node, attr_css)
            .into_iter()
            .filter(|(prop, _, _)| {
                !(scale.is_some()
                    && (prop.eq_ignore_ascii_case("stroke-dasharray")
                        || prop.eq_ignore_ascii_case("stroke-dashoffset")))
            })
            .map(|(prop, val, important)| {
                if important {
                    format!("{prop}:{val} !important")
                } else {
                    format!("{prop}:{val}")
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut injected_dash_styles: Vec<(&'static str, String)> = Vec::new();
    let mut replace_inline_da = false;
    let mut replace_inline_do = false;
    if let Some(s) = scale {
        if !keep_xml_dash_attrs {
            apply_path_length_scale_to_overrides(node, &mut overrides, s);
        }
        if let Some((val, is_local)) = resolved_dash.dasharray {
            if !is_local {
                if let Some(scaled) = scale_dash_array_value(val, s) {
                    injected_dash_styles.push(("stroke-dasharray", scaled));
                    replace_inline_da = true;
                } else if (strip_dash_important && resolved_dash.has_css_important)
                    || has_pl_selector
                {
                    injected_dash_styles.push(("stroke-dasharray", val.to_owned()));
                    replace_inline_da = true;
                }
            } else if keep_xml_dash_attrs
                && !inline_style_declares_prop(node, "stroke-dasharray")
                && let Some(scaled) = scale_dash_array_value(val, s)
            {
                injected_dash_styles.push(("stroke-dasharray", scaled));
            }
        }
        if let Some((val, is_local)) = resolved_dash.dashoffset {
            if !is_local {
                if let Some(scaled) = scale_dash_offset_value(val, s) {
                    injected_dash_styles.push(("stroke-dashoffset", scaled));
                    replace_inline_do = true;
                } else if (strip_dash_important && resolved_dash.has_css_important)
                    || has_pl_selector
                {
                    injected_dash_styles.push(("stroke-dashoffset", val.to_owned()));
                    replace_inline_do = true;
                }
            } else if keep_xml_dash_attrs
                && !inline_style_declares_prop(node, "stroke-dashoffset")
                && let Some(scaled) = scale_dash_offset_value(val, s)
            {
                injected_dash_styles.push(("stroke-dashoffset", scaled));
            }
        }
    } else if strip_dash_important && resolved_dash.has_css_important {
        let local = crate::svg::resolve_node_local_dash_props(node, dash_rules);
        if matches!(local.dasharray, Some((_, false)))
            && let Some((val, _)) = resolved_dash.dasharray
        {
            injected_dash_styles.push(("stroke-dasharray", val.to_owned()));
            replace_inline_da = true;
        }
        if matches!(local.dashoffset, Some((_, false)))
            && let Some((val, _)) = resolved_dash.dashoffset
        {
            injected_dash_styles.push(("stroke-dashoffset", val.to_owned()));
            replace_inline_do = true;
        }
    }

    out.push('<');
    crate::svg::write_elem_qname(out, node);
    if is_root && !node.namespaces().any(|ns| ns.name().is_none()) {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    crate::svg::write_element_namespaces(out, node, is_root);
    let mut wrote_style = false;
    for attr in node.attributes() {
        let mut qualified = String::new();
        crate::svg::write_attr_qname(&mut qualified, node, &attr);
        if scale.is_some() && qualified == "pathLength" {
            continue;
        }
        if qualified == "style"
            && (scale.is_some()
                || replace_inline_da
                || replace_inline_do
                || !pl_dep_styles.is_empty()
                || !injected_dash_styles.is_empty())
        {
            wrote_style = true;
            let mut scaled = rewrite_inline_style_dashes(
                attr.value(),
                scale,
                replace_inline_da,
                replace_inline_do,
            );
            if !pl_dep_styles.is_empty() {
                let prefix = pl_dep_styles.join(";");
                if scaled.is_empty() {
                    scaled = prefix;
                } else {
                    scaled = format!("{prefix};{scaled}");
                }
            }
            for (prop, val) in &injected_dash_styles {
                if !scaled.is_empty() {
                    scaled.push(';');
                }
                scaled.push_str(prop);
                scaled.push(':');
                scaled.push_str(val);
            }
            if !scaled.is_empty() {
                push_attr(out, "style", &scaled);
            }
            continue;
        }
        if let Some(ov) = overrides.get(&qualified) {
            push_attr(out, &qualified, ov);
            continue;
        }
        push_attr(out, &qualified, attr.value());
    }
    if !wrote_style && (!pl_dep_styles.is_empty() || !injected_dash_styles.is_empty()) {
        let mut parts: Vec<String> = pl_dep_styles;
        for (k, v) in &injected_dash_styles {
            parts.push(format!("{k}:{v}"));
        }
        let style_str = parts.join(";");
        push_attr(out, "style", &style_str);
    }
    if node.tag_name().name() == "style" && strip_dash_important {
        let combined = crate::svg::element_text_content(node);
        if combined.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        let stripped = strip_important_from_style_text_for(&combined, |p| {
            p.eq_ignore_ascii_case("stroke-dasharray")
                || p.eq_ignore_ascii_case("stroke-dashoffset")
        });
        escape_xml_text(out, &stripped);
        out.push_str("</");
        crate::svg::write_elem_qname(out, node);
        out.push('>');
        return;
    }
    let has_child = node.children().any(|c| c.is_element() || c.is_text());
    if !has_child {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for child in node.children() {
        if child.is_element() {
            emit_static_with_resolved_path_length(
                child,
                dash_rules,
                pl_attr_css,
                strip_dash_important,
                node_vb,
                false,
                out,
            );
        } else if child.is_text()
            && let Some(t) = child.text()
        {
            escape_xml_text(out, t);
        }
    }
    out.push_str("</");
    crate::svg::write_elem_qname(out, node);
    out.push('>');
}

fn push_cubic(out: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) {
    for step in 1..=16 {
        let u = step as f32 / 16.0;
        let inv = 1.0 - u;
        let px = inv * inv * inv * p0.0
            + 3.0 * inv * inv * u * p1.0
            + 3.0 * inv * u * u * p2.0
            + u * u * u * p3.0;
        let py = inv * inv * inv * p0.1
            + 3.0 * inv * inv * u * p1.1
            + 3.0 * inv * u * u * p2.1
            + u * u * u * p3.1;
        out.push((px, py));
    }
}

fn push_quad(out: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) {
    for step in 1..=12 {
        let u = step as f32 / 12.0;
        let inv = 1.0 - u;
        let px = inv * inv * p0.0 + 2.0 * inv * u * p1.0 + u * u * p2.0;
        let py = inv * inv * p0.1 + 2.0 * inv * u * p1.1 + u * u * p2.1;
        out.push((px, py));
    }
}

/// Tessellates an SVG elliptical arc (W3C SVG 1.1 Appendix F.6.5) into 16 polyline segments.
fn push_arc(
    out: &mut Vec<(f32, f32)>,
    start: (f32, f32),
    rx_in: f32,
    ry_in: f32,
    x_axis_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    end: (f32, f32),
) {
    if start.0 == end.0 && start.1 == end.1 {
        return;
    }
    let dx = (f64::from(start.0) - f64::from(end.0)) * 0.5;
    let dy = (f64::from(start.1) - f64::from(end.1)) * 0.5;
    let mut rx = f64::from(rx_in.abs());
    let mut ry = f64::from(ry_in.abs());
    if rx < 1e-9 || ry < 1e-9 {
        out.push(end);
        return;
    }
    let phi = f64::from(x_axis_rot_deg).to_radians();
    let (sin_phi, cos_phi) = phi.d_sin_cos();
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = rx2 * y1p2 + ry2 * x1p2;
    let coef = if den > 0.0 {
        let sign = if large_arc == sweep { -1.0 } else { 1.0 };
        sign * (num / den).sqrt()
    } else {
        0.0
    };
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (f64::from(start.0) + f64::from(end.0)) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (f64::from(start.1) + f64::from(end.1)) * 0.5;

    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let cross = ux * vy - uy * vx;
        let dot = ux * vx + uy * vy;
        cross.d_atan2(dot)
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut dtheta = angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }

    let steps = ((dtheta.abs() / 0.025).ceil() as usize).clamp(16, 256);
    for step in 1..=steps {
        let theta = theta1 + dtheta * (step as f64 / steps as f64);
        let (st, ct) = theta.d_sin_cos();
        let px = cos_phi * rx * ct - sin_phi * ry * st + cx;
        let py = sin_phi * rx * ct + cos_phi * ry * st + cy;
        out.push((px as f32, py as f32));
    }
}

// --- CSS @keyframes parsing & evaluation ------------------------------------

const MAX_CSS_NESTING_DEPTH: usize = 64;

fn parse_stylesheet_items_recursive(
    css: &str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    info: &mut CssStyleInfo,
    depth: usize,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        match item {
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
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(body),
            } => {
                seen_non_ns = true;
                if let Some(kf_name) = keyframes_rule_name(&name, prelude) {
                    let frames = parse_keyframe_blocks(body);
                    // Per CSS Animations §3, a later `@keyframes` rule with the same name
                    // overrides any earlier rule even when its block is empty.
                    info.keyframes.insert(kf_name, frames);
                } else if name.eq_ignore_ascii_case("media")
                    && is_unconditional_media_prelude(prelude)
                {
                    parse_stylesheet_items_recursive(body, false, namespaces, info, depth + 1);
                }
            }
            CssSheetItem::QualifiedRule {
                prelude: sel_str,
                body,
            } => {
                seen_non_ns = true;
                let ns_snapshot = (!namespaces.is_empty()).then(|| namespaces.clone());
                let selectors: Vec<String> = split_css_selector_list(sel_str)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                let rule_mentions_style = selectors
                    .iter()
                    .any(|s| selector_mentions_attr_ns(s, "style", ns_snapshot.as_ref()));
                if rule_mentions_style {
                    info.has_style_attr_selector = true;
                }
                let mut static_decls: Vec<(String, String, bool)> = Vec::new();
                for decl in parse_css_decls(body) {
                    if decl.name.is_empty() || decl.value.is_empty() {
                        continue;
                    }
                    let is_pres = is_css_presentation_prop(&decl.name);
                    if is_pres {
                        info.static_css_props.insert(decl.name.clone());
                    }
                    let keep_for_style_rule = rule_mentions_style
                        && !decl.name.starts_with("animation")
                        && !decl.name.starts_with("-webkit-animation")
                        && !decl.name.starts_with("-moz-animation");
                    if is_pres
                        || matches!(
                            decl.name.as_str(),
                            "transform"
                                | "-webkit-transform"
                                | "transform-origin"
                                | "-webkit-transform-origin"
                                | "transform-box"
                        )
                        || (decl.important
                            && matches!(
                                decl.name.as_str(),
                                "x" | "y"
                                    | "width"
                                    | "height"
                                    | "rx"
                                    | "ry"
                                    | "cx"
                                    | "cy"
                                    | "r"
                                    | "d"
                            ))
                        || keep_for_style_rule
                    {
                        static_decls.push((decl.name, decl.value.to_owned(), decl.important));
                    }
                }
                if !static_decls.is_empty() && !selectors.is_empty() {
                    info.static_rules.push(CssStaticRule {
                        selectors,
                        namespaces: ns_snapshot.clone(),
                        decls: static_decls,
                    });
                }
                if let Some(rule) = parse_css_rule(sel_str, body, ns_snapshot) {
                    info.rules.push(rule);
                }
            }
        }
    }
}

fn parse_stylesheet(doc: &Document<'_>) -> CssStyleInfo {
    let mut info = CssStyleInfo::default();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && is_svg_ns_element(*n) && n.tag_name().name() == "style")
    {
        if let Some(ty) = node.attribute("type").map(str::trim)
            && !ty.is_empty()
            && !ty
                .split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/css"))
        {
            continue;
        }
        if node
            .attribute("media")
            .is_some_and(|m| !is_unconditional_media_prelude(m))
        {
            continue;
        }
        let txt = crate::svg::element_text_content(node);
        if txt.is_empty() {
            continue;
        }
        let mut namespaces = CssNamespaces::default();
        parse_stylesheet_items_recursive(txt.as_ref(), true, &mut namespaces, &mut info, 0);
    }
    info
}

fn parse_keyframe_blocks(body: &str) -> Vec<CssKeyframe> {
    let mut frames: Vec<CssKeyframe> = Vec::new();
    for item in parse_stylesheet_items(body) {
        let CssSheetItem::QualifiedRule {
            prelude: sel,
            body: decl_body,
        } = item
        else {
            continue;
        };
        let decls = parse_declarations(decl_body);
        let parts = split_css_selector_list(sel);
        let mut parsed_offsets: Vec<f64> = Vec::with_capacity(parts.len());
        let mut all_valid = !parts.is_empty();
        for part in parts {
            let p = part.trim().to_ascii_lowercase();
            let offset = if p == "from" {
                Some(0.0_f64)
            } else if p == "to" {
                Some(1.0_f64)
            } else if let Some(pct) = p.strip_suffix('%') {
                pct.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
                    .map(|v| v / 100.0)
            } else {
                None
            };
            if let Some(off) = offset {
                parsed_offsets.push(off);
            } else {
                all_valid = false;
                break;
            }
        }
        if !all_valid {
            continue;
        }
        for off in parsed_offsets {
            let mut props = decls.clone();
            let timing_function = props
                .remove("animation-timing-function")
                .or_else(|| props.remove("-webkit-animation-timing-function"))
                .and_then(|v| parse_css_easing(&v));
            if let Some(existing) = frames.iter_mut().find(|f| (f.offset - off).abs() <= 1e-12) {
                existing.props.extend(props);
                if timing_function.is_some() {
                    existing.timing_function = timing_function;
                }
            } else {
                frames.push(CssKeyframe {
                    offset: off,
                    props,
                    timing_function,
                });
            }
        }
    }
    frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    frames
}

fn parse_css_anim_decl(decls: &[(String, String, bool)]) -> CssAnimDecl {
    let mut out = CssAnimDecl::default();
    for (k, v, imp) in decls {
        match k.as_str() {
            "animation" | "-webkit-animation" => {
                let segments = split_top_level_commas(v);
                if segments.len() == 1
                    && matches!(
                        tokenize_css_shorthand(segments[0]).as_slice(),
                        [CssShorthandToken::Ident(s)] if s.eq_ignore_ascii_case("inherit")
                    )
                {
                    out.ops.push((CssAnimOp::InheritMask(ANIM_INH_ALL), *imp));
                } else if segments.len() == 1
                    && matches!(
                        tokenize_css_shorthand(segments[0]).as_slice(),
                        [CssShorthandToken::Ident(s)]
                            if s.eq_ignore_ascii_case("none")
                                || s.eq_ignore_ascii_case("initial")
                                || s.eq_ignore_ascii_case("unset")
                    )
                {
                    out.ops.push((CssAnimOp::Shorthand(Vec::new()), *imp));
                } else {
                    let list: Option<Vec<(CssAnimName, CssAnimBinding)>> = segments
                        .into_iter()
                        .map(|seg| parse_animation_shorthand(seg.trim()))
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Shorthand(list), *imp));
                    }
                }
            }
            "animation-name" | "-webkit-animation-name" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops.push((CssAnimOp::Names(vec![CssAnimName::None]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops.push((CssAnimOp::InheritMask(ANIM_INH_NAMES), *imp));
                } else {
                    let list: Option<Vec<CssAnimName>> = split_top_level_commas(v)
                        .into_iter()
                        .map(parse_animation_name_token)
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Names(list), *imp));
                    }
                }
            }
            "animation-duration" | "-webkit-animation-duration" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops.push((CssAnimOp::Durations(vec![0.0]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_DURATIONS), *imp));
                } else {
                    let list: Option<Vec<f64>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| {
                            parse_duration_f64(Some(s.trim()))
                                .filter(|&d| d.is_finite() && d >= 0.0)
                        })
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Durations(list), *imp));
                    }
                }
            }
            "animation-delay" | "-webkit-animation-delay" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops.push((CssAnimOp::Delays(vec![0.0]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_DELAYS), *imp));
                } else {
                    let list: Option<Vec<f64>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| parse_duration_f64(Some(s.trim())))
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Delays(list), *imp));
                    }
                }
            }
            "animation-iteration-count" | "-webkit-animation-iteration-count" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops
                        .push((CssAnimOp::Iterations(vec![(false, 1.0)]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_ITERATIONS), *imp));
                } else {
                    let list: Option<Vec<(bool, f64)>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| {
                            let t = s.trim();
                            if t.eq_ignore_ascii_case("infinite") {
                                Some((true, f64::INFINITY))
                            } else {
                                t.parse::<f64>()
                                    .ok()
                                    .filter(|n| n.is_finite() && *n >= 0.0)
                                    .map(|n| (false, n))
                            }
                        })
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Iterations(list), *imp));
                    }
                }
            }
            "animation-timing-function" | "-webkit-animation-timing-function" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops
                        .push((CssAnimOp::Easings(vec![CssEasing::default()]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_EASINGS), *imp));
                } else {
                    let list: Option<Vec<CssEasing>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| parse_css_easing(s.trim()))
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Easings(list), *imp));
                    }
                }
            }
            "animation-direction" | "-webkit-animation-direction" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops
                        .push((CssAnimOp::Directions(vec![CssDirection::Normal]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_DIRECTIONS), *imp));
                } else {
                    let list: Option<Vec<CssDirection>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| parse_css_direction(s.trim()))
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::Directions(list), *imp));
                    }
                }
            }
            "animation-fill-mode" | "-webkit-animation-fill-mode" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops.push((
                        CssAnimOp::FillModes(vec![CssFillMode {
                            forwards: false,
                            backwards: false,
                        }]),
                        *imp,
                    ));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_FILL_MODES), *imp));
                } else {
                    let list: Option<Vec<CssFillMode>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| parse_css_fill_mode(s.trim()))
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::FillModes(list), *imp));
                    }
                }
            }
            "animation-play-state" | "-webkit-animation-play-state" => {
                let vt = v.trim();
                if vt.eq_ignore_ascii_case("initial") || vt.eq_ignore_ascii_case("unset") {
                    out.ops.push((CssAnimOp::PlayStates(vec![false]), *imp));
                } else if vt.eq_ignore_ascii_case("inherit") {
                    out.ops
                        .push((CssAnimOp::InheritMask(ANIM_INH_PLAY_STATES), *imp));
                } else {
                    let list: Option<Vec<bool>> = split_top_level_commas(v)
                        .into_iter()
                        .map(|s| match s.trim().to_ascii_lowercase().as_str() {
                            "paused" => Some(true),
                            "running" => Some(false),
                            _ => None,
                        })
                        .collect();
                    if let Some(list) = list
                        && !list.is_empty()
                    {
                        out.ops.push((CssAnimOp::PlayStates(list), *imp));
                    }
                }
            }
            "transform-origin" | "-webkit-transform-origin" => {
                out.ops.push((CssAnimOp::TransformOrigin(v.clone()), *imp));
            }
            "transform-box" => match v.trim().to_ascii_lowercase().as_str() {
                "fill-box" | "content-box" => {
                    out.ops
                        .push((CssAnimOp::TransformBox(CssTransformBox::FillBox), *imp));
                }
                "stroke-box" | "border-box" => {
                    out.ops
                        .push((CssAnimOp::TransformBox(CssTransformBox::StrokeBox), *imp));
                }
                "view-box" => {
                    out.ops
                        .push((CssAnimOp::TransformBox(CssTransformBox::ViewBox), *imp));
                }
                _ => {}
            },
            _ => {}
        }
    }
    out
}

fn parse_css_rule(
    selectors_raw: &str,
    body: &str,
    namespaces: Option<CssNamespaces>,
) -> Option<CssRule> {
    let selectors: Vec<String> = split_css_selector_list(selectors_raw)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if selectors.is_empty() {
        return None;
    }
    let decls = parse_declarations_ordered(body);
    let decl = parse_css_anim_decl(&decls);
    if decl.is_empty() {
        return None;
    }
    Some(CssRule {
        selectors,
        namespaces,
        decl,
    })
}

fn parse_css_direction(tok: &str) -> Option<CssDirection> {
    match tok.to_ascii_lowercase().as_str() {
        "normal" => Some(CssDirection::Normal),
        "reverse" => Some(CssDirection::Reverse),
        "alternate" => Some(CssDirection::Alternate),
        "alternate-reverse" => Some(CssDirection::AlternateReverse),
        _ => None,
    }
}

fn parse_css_fill_mode(tok: &str) -> Option<CssFillMode> {
    match tok.to_ascii_lowercase().as_str() {
        "none" => Some(CssFillMode {
            forwards: false,
            backwards: false,
        }),
        "forwards" => Some(CssFillMode {
            forwards: true,
            backwards: false,
        }),
        "backwards" => Some(CssFillMode {
            forwards: false,
            backwards: true,
        }),
        "both" => Some(CssFillMode {
            forwards: true,
            backwards: true,
        }),
        _ => None,
    }
}

fn parse_animation_shorthand(shorthand: &str) -> Option<(CssAnimName, CssAnimBinding)> {
    let tokens = tokenize_css_shorthand(shorthand);
    let mut name: Option<CssAnimName> = None;
    let mut times: Vec<f64> = Vec::new();
    let mut indefinite = false;
    let mut repeat_count = 1.0_f64;
    let mut fill = CssFillMode::default();
    let mut easing = CssEasing::default();
    let mut direction = CssDirection::Normal;
    let mut paused = false;
    let mut saw_iter = false;
    let mut saw_fill = false;
    let mut saw_dir = false;
    let mut saw_play = false;
    let mut saw_easing = false;
    let mut saw_any_valid = false;

    for token in tokens {
        match token {
            CssShorthandToken::QuotedString(s) => {
                if name.is_some() {
                    return None;
                }
                name = Some(CssAnimName::Named(s));
                saw_any_valid = true;
            }
            CssShorthandToken::Ident(tok) => {
                let lower = tok.to_ascii_lowercase();
                if lower == "infinite" && !saw_iter {
                    indefinite = true;
                    repeat_count = f64::INFINITY;
                    saw_iter = true;
                    saw_any_valid = true;
                } else if lower == "none" && !saw_fill {
                    saw_fill = true;
                    saw_any_valid = true;
                } else if lower == "none" && name.is_none() {
                    name = Some(CssAnimName::None);
                    saw_any_valid = true;
                } else if !saw_fill && let Some(fm) = parse_css_fill_mode(&lower) {
                    fill = fm;
                    saw_fill = true;
                    saw_any_valid = true;
                } else if !saw_dir && let Some(d) = parse_css_direction(&lower) {
                    direction = d;
                    saw_dir = true;
                    saw_any_valid = true;
                } else if !saw_play && lower == "running" {
                    paused = false;
                    saw_play = true;
                    saw_any_valid = true;
                } else if !saw_play && lower == "paused" {
                    paused = true;
                    saw_play = true;
                    saw_any_valid = true;
                } else if !saw_easing && let Some(e) = parse_css_easing(&tok) {
                    easing = e;
                    saw_easing = true;
                    saw_any_valid = true;
                } else if name.is_none()
                    && !matches!(
                        lower.as_str(),
                        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
                    )
                {
                    name = Some(CssAnimName::Named(tok));
                    saw_any_valid = true;
                } else {
                    return None;
                }
            }
            CssShorthandToken::Raw(tok) => {
                let lower = tok.to_ascii_lowercase();
                if !saw_easing && let Some(e) = parse_css_easing(&tok) {
                    easing = e;
                    saw_easing = true;
                    saw_any_valid = true;
                } else if (lower.ends_with("ms") || lower.ends_with('s'))
                    && let Some(d) = parse_duration_f64(Some(&tok))
                {
                    if times.len() >= 2 {
                        return None;
                    }
                    times.push(d);
                    saw_any_valid = true;
                } else if !saw_iter
                    && let Ok(n) = tok.parse::<f64>()
                    && n.is_finite()
                    && n >= 0.0
                {
                    repeat_count = n;
                    saw_iter = true;
                    saw_any_valid = true;
                } else {
                    return None;
                }
            }
        }
    }

    // Per CSS Animations §3.9, negative `animation-duration` invalidates the entire declaration.
    if times.first().is_some_and(|&d| !d.is_finite() || d < 0.0) {
        return None;
    }

    let anim_name = match name {
        Some(n) => n,
        None if saw_any_valid => CssAnimName::None,
        None => return None,
    };
    let binding_name = match &anim_name {
        CssAnimName::Named(n) => n.clone(),
        CssAnimName::None => String::new(),
    };
    let dur = times.first().copied().unwrap_or(0.0);
    let delay = times.get(1).copied().unwrap_or(0.0);
    Some((
        anim_name,
        CssAnimBinding {
            name: binding_name,
            dur,
            delay,
            indefinite,
            repeat_count,
            fill_forwards: fill.forwards,
            fill_backwards: fill.backwards,
            easing,
            direction,
            paused,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_css_animation(
    anim: &CssAnimBinding,
    frames: &[CssKeyframe],
    time: f32,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    transform_box: CssTransformBox,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut out = evaluate_css_animation_pass(
        anim, frames, time, node, css, transform_box, view_box, overrides, None, false,
    );
    let merged_owned;
    let eff_overrides = if out.is_empty() {
        overrides
    } else {
        merged_owned = {
            let mut m = overrides.clone();
            for (k, v) in &out {
                if !node_has_important_css_prop(node, k, css) {
                    m.insert(k.clone(), sanitize_svg_attr_value(k, v.clone()));
                }
            }
            m
        };
        &merged_owned
    };
    let tf_out = evaluate_css_animation_pass(
        anim,
        frames,
        time,
        node,
        css,
        transform_box,
        view_box,
        eff_overrides,
        None,
        true,
    );
    out.extend(tf_out);
    out
}

#[allow(clippy::too_many_arguments)]
fn evaluate_css_animation_pass(
    anim: &CssAnimBinding,
    frames: &[CssKeyframe],
    time: f32,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    transform_box: CssTransformBox,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
    override_ref_box: Option<(f32, f32, f32, f32)>,
    only_transform: bool,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let eval_time = if anim.paused { 0.0 } else { time };
    let timing = Timing {
        begins: vec![anim.delay],
        smil_intervals: Vec::new(),
        dur: anim.dur,
        indefinite: anim.indefinite,
        repeat_count: anim.repeat_count,
        fill_forwards: anim.fill_forwards,
        fill_backwards: anim.fill_backwards,
        cycle_period: None,
        periodic_begins: Vec::new(),
        restart_when_not_active: false,
    };
    let Some((t, cycle_map)) = timing.local_progress_directed_with_cycle(eval_time, anim.direction)
    else {
        return out;
    };
    let before_active = !reached_time_boundary(eval_time, anim.delay);

    let mut prop_names: Vec<&String> = frames
        .iter()
        .flat_map(|f| f.props.keys())
        .filter(|p| (p.as_str() == "transform") == only_transform)
        .collect();
    prop_names.sort();
    prop_names.dedup();

    for prop in prop_names {
        let mut stops: Vec<(f64, String, Option<CssEasing>)> = frames
            .iter()
            .filter_map(|f| {
                f.props
                    .get(prop)
                    .map(|v| (f.offset, v.clone(), f.timing_function))
            })
            .collect();
        if stops.is_empty() {
            continue;
        }
        // Per CSS Animations spec, synthesize implicit 0% / 100% stops from the element's
        // underlying value (including earlier CSS/SMIL animations in `overrides`).
        if stops[0].0 > 1e-12 {
            let base = overrides
                .get(prop)
                .cloned()
                .unwrap_or_else(|| neutral_css_value(prop, &stops[0].1, node, css));
            stops.insert(0, (0.0, base, None));
        }
        if stops.last().is_some_and(|(off, _, _)| *off < 1.0 - 1e-12) {
            let sample = stops.last().map(|(_, v, _)| v.as_str()).unwrap_or("");
            let base = overrides
                .get(prop)
                .cloned()
                .unwrap_or_else(|| neutral_css_value(prop, sample, node, css));
            stops.push((1.0, base, None));
        }

        if stops.len() == 1 || t < stops[0].0 || (before_active && t <= stops[0].0) {
            out.insert(prop.clone(), stops[0].1.clone());
            continue;
        }
        if reached_stop_at(
            t,
            stops[stops.len() - 2].0,
            stops[stops.len() - 1].0,
            eval_time,
            cycle_map,
        ) {
            out.insert(prop.clone(), stops[stops.len() - 1].1.clone());
            continue;
        }
        let mut seg = 0;
        while seg + 2 < stops.len()
            && reached_stop_at(t, stops[seg].0, stops[seg + 1].0, eval_time, cycle_map)
        {
            seg += 1;
        }
        let (t0, ref v0, seg_easing) = stops[seg];
        let (t1, ref v1, _) = stops[seg + 1];
        let raw = if (t1 - t0).abs() < 1e-12 {
            1.0
        } else {
            ((t - t0) / (t1 - t0)).clamp(0.0, 1.0)
        };
        let seg_time_map = cycle_map.map(|(cs, dur, rev)| {
            let seg_dur = (t1 - t0) * dur;
            let seg_start = if rev {
                cs + (1.0 - t1) * dur
            } else {
                cs + t0 * dur
            };
            (seg_start, seg_dur, rev)
        });
        let eased = seg_easing
            .unwrap_or(anim.easing)
            .evaluate_at(raw, eval_time, seg_time_map);
        let value = if prop == "transform" {
            let (_, _, ref_w, ref_h) = override_ref_box.unwrap_or_else(|| {
                resolve_transform_reference_box(transform_box, node, css, view_box, overrides)
            });
            interpolate_css_transform(v0, v1, eased, (ref_w, ref_h))
        } else if prop.eq_ignore_ascii_case("visibility") {
            let v0_vis = v0.trim().eq_ignore_ascii_case("visible");
            let v1_vis = v1.trim().eq_ignore_ascii_case("visible");
            if v0_vis != v1_vis {
                if (v0_vis && eased < 1.0) || (v1_vis && eased > 0.0) {
                    "visible".to_owned()
                } else if v0_vis {
                    v1.clone()
                } else {
                    v0.clone()
                }
            } else {
                interpolate_value(v0, v1, eased)
            }
        } else if prop.eq_ignore_ascii_case("display") {
            let v0_none = v0.trim().eq_ignore_ascii_case("none");
            let v1_none = v1.trim().eq_ignore_ascii_case("none");
            if v0_none != v1_none {
                if v0_none {
                    if eased > 0.0 { v1.clone() } else { v0.clone() }
                } else if eased < 1.0 {
                    v0.clone()
                } else {
                    v1.clone()
                }
            } else {
                interpolate_value(v0, v1, eased)
            }
        } else {
            interpolate_value(v0, v1, eased)
        };
        out.insert(prop.clone(), value);
    }
    out
}

fn is_inherited_svg_prop(prop: &str) -> bool {
    matches!(
        prop.to_ascii_lowercase().as_str(),
        "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "color"
            | "visibility"
            | "font-size"
            | "font-weight"
            | "letter-spacing"
            | "word-spacing"
    )
}

#[inline]
fn css_prop_eq(a: &str, b: &str) -> bool {
    if a.starts_with("--") || b.starts_with("--") {
        a == b
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

fn resolve_local_static_prop_value_with_styles(
    node: Node<'_, '_>,
    prop: &str,
    css: &CssStyleInfo,
    include_xml_attr: bool,
    emitted_styles: Option<&HashMap<NodeId, String>>,
) -> Option<(String, bool)> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    struct Prio {
        important: bool,
        origin: u8,
        spec: (u16, u16, u16),
        order: usize,
    }
    let mut best: Option<(String, Prio)> = None;
    let mut assign = |val: &str, prio: Prio| {
        let t = val.trim();
        if !t.is_empty() && best.as_ref().is_none_or(|(_, cur)| prio >= *cur) {
            best = Some((t.to_owned(), prio));
        }
    };
    if include_xml_attr
        && let Some(attr_val) = node.attribute(prop)
    {
        assign(
            attr_val,
            Prio {
                important: false,
                origin: 0,
                spec: (0, 0, 0),
                order: 0,
            },
        );
    }
    for (rule_idx, rule) in css.static_rules.iter().enumerate() {
        let Some(spec) = rule
            .selectors
            .iter()
            .filter_map(|s| match emitted_styles {
                Some(overrides) => selector_specificity_if_matches_with_styles_ns(
                    s,
                    node,
                    overrides,
                    rule.namespaces.as_ref(),
                ),
                None => selector_specificity_if_matches_ns(s, node, rule.namespaces.as_ref()),
            })
            .max()
        else {
            continue;
        };
        for (p, v, important) in &rule.decls {
            if css_prop_eq(p, prop) {
                assign(
                    v,
                    Prio {
                        important: *important,
                        origin: 1,
                        spec,
                        order: rule_idx,
                    },
                );
            }
        }
    }
    let style_opt = if let Some(overrides) = emitted_styles
        && let Some(st) = overrides.get(&node.id())
    {
        (!st.is_empty()).then_some(st.as_str())
    } else {
        node.attribute("style")
    };
    if let Some(style) = style_opt {
        for (idx, decl) in parse_css_decls(style).into_iter().enumerate() {
            if css_prop_eq(&decl.name, prop) {
                assign(
                    decl.value,
                    Prio {
                        important: decl.important,
                        origin: 2,
                        spec: (0, 0, 0),
                        order: idx + 1,
                    },
                );
            }
        }
    }
    best.map(|(v, p)| (v, p.important))
}

fn resolve_local_static_prop_value(
    node: Node<'_, '_>,
    prop: &str,
    css: &CssStyleInfo,
    include_xml_attr: bool,
) -> Option<String> {
    resolve_local_static_prop_value_with_styles(node, prop, css, include_xml_attr, None)
        .map(|(v, _)| v)
}

fn resolve_static_prop_value_with_styles(
    node: Node<'_, '_>,
    prop: &str,
    css: &CssStyleInfo,
    emitted_styles: Option<&HashMap<NodeId, String>>,
) -> Option<String> {
    let inherited = is_inherited_svg_prop(prop);
    let mut cur = Some(node);
    let mut depth = 0usize;
    while let Some(el) = cur {
        if depth > MAX_SVG_DOM_DEPTH {
            break;
        }
        depth += 1;
        if let Some((val, _)) =
            resolve_local_static_prop_value_with_styles(el, prop, css, true, emitted_styles)
        {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("inherit")
                || (inherited
                    && (trimmed.eq_ignore_ascii_case("unset")
                        || trimmed.eq_ignore_ascii_case("revert")
                        || trimmed.eq_ignore_ascii_case("revert-layer")))
            {
                cur = el.parent_element();
                continue;
            }
            if trimmed.eq_ignore_ascii_case("initial")
                || trimmed.eq_ignore_ascii_case("unset")
                || trimmed.eq_ignore_ascii_case("revert")
                || trimmed.eq_ignore_ascii_case("revert-layer")
            {
                return None;
            }
            return Some(val);
        }
        if !inherited {
            return None;
        }
        cur = el.parent_element();
    }
    None
}

fn resolve_static_prop_value(node: Node<'_, '_>, prop: &str, css: &CssStyleInfo) -> Option<String> {
    resolve_static_prop_value_with_styles(node, prop, css, None)
}

fn svg_initial_attr_value(attr: &str) -> &'static str {
    match attr.to_ascii_lowercase().as_str() {
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "flood-opacity"
        | "stroke-width" => "1",
        "stroke-miterlimit" => "4",
        "fill" | "stop-color" | "flood-color" => "#000000",
        "stroke" | "stroke-dasharray" => "none",
        _ => "0",
    }
}

fn smil_base_attr_value(node: Node<'_, '_>, attr: &str, css: &CssStyleInfo) -> String {
    resolve_static_prop_value(node, attr, css)
        .unwrap_or_else(|| svg_initial_attr_value(attr).to_owned())
}

fn is_css_none_transform_keyword(val: &str) -> bool {
    val.eq_ignore_ascii_case("none")
        || val.eq_ignore_ascii_case("initial")
        || val.eq_ignore_ascii_case("unset")
        || val.eq_ignore_ascii_case("revert")
        || val.eq_ignore_ascii_case("revert-layer")
}

fn svg_initial_css_prop_value(prop: &str) -> &'static str {
    match prop.to_ascii_lowercase().as_str() {
        "display" => "inline",
        "visibility" => "visible",
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" | "flood-opacity"
        | "stroke-width" => "1",
        "stroke-miterlimit" => "4",
        "fill" | "stop-color" | "flood-color" => "#000000",
        "stroke" | "transform" | "-webkit-transform" | "stroke-dasharray" | "clip-path"
        | "mask" | "filter" => "none",
        "stroke-dashoffset" => "0",
        "stroke-linecap" => "butt",
        "stroke-linejoin" => "miter",
        "fill-rule" | "clip-rule" => "nonzero",
        _ => "unset",
    }
}

/// Compensates stylesheet rules mentioning `[style]` whose winning specificity on `node`
/// increases once `emitted_styles` (including ancestors, earlier siblings, and `node` itself)
/// is applied (e.g. `rect[style] { display:none }`, `rect, #a[style] { display:none }`,
/// `g[style] rect { display:none }`).
fn compensate_newly_activated_style_rules(
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    attr_overrides: &HashMap<String, String>,
    emitted_styles: &mut HashMap<NodeId, String>,
    initial_style: &str,
) -> String {
    let orig_style = node.attribute("style").unwrap_or("");
    if initial_style.is_empty() && orig_style.is_empty() && emitted_styles.is_empty() {
        return String::new();
    }
    let mut decls: Vec<(String, String, bool)> = parse_css_decls(initial_style)
        .into_iter()
        .filter(|d| !d.name.is_empty() && !d.value.is_empty())
        .map(|d| (d.name, d.value.to_owned(), d.important))
        .collect();
    let serialize = |list: &[(String, String, bool)]| -> String {
        list.iter()
            .map(|(p, v, imp)| {
                if *imp {
                    format!("{p}:{v} !important")
                } else {
                    format!("{p}:{v}")
                }
            })
            .collect::<Vec<_>>()
            .join(";")
    };
    let mut cur = initial_style.to_owned();
    let mut any_modified = false;
    for _ in 0..4 {
        if cur != orig_style {
            emitted_styles.insert(node.id(), cur.clone());
        } else {
            emitted_styles.remove(&node.id());
        }
        let mut changed = false;
        for rule in &css.static_rules {
            if !rule
                .selectors
                .iter()
                .any(|s| selector_mentions_attr_ns(s, "style", rule.namespaces.as_ref()))
            {
                continue;
            }
            let prev_spec = rule
                .selectors
                .iter()
                .filter_map(|s| {
                    selector_specificity_if_matches_ns(s, node, rule.namespaces.as_ref())
                })
                .max();
            let now_spec = rule
                .selectors
                .iter()
                .filter_map(|s| {
                    selector_specificity_if_matches_with_styles_ns(
                        s,
                        node,
                        emitted_styles,
                        rule.namespaces.as_ref(),
                    )
                })
                .max();
            if now_spec == prev_spec {
                continue;
            }
            for (prop, _, rule_imp) in &rule.decls {
                let is_tf = prop == "transform" || prop == "-webkit-transform";
                let is_animated_prop = if is_tf {
                    attr_overrides.contains_key("transform")
                } else {
                    attr_overrides
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case(prop))
                };
                if is_animated_prop {
                    // Never clobber an active animation override with a pre-edit static value;
                    // only upgrade its inline `!important` if a newly-activated `[style]` rule
                    // declares `!important` on the same property.
                    if now_spec > prev_spec && *rule_imp {
                        if let Some(existing) = decls.iter_mut().rev().find(|(p, _, _)| p == prop) {
                            if !existing.2 {
                                existing.2 = true;
                                changed = true;
                            }
                        } else if !is_tf
                            && let Some((_, anim_val)) = attr_overrides
                                .iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case(prop))
                        {
                            decls.push((prop.clone(), anim_val.clone(), true));
                            changed = true;
                        }
                    }
                    continue;
                }
                // R37-07: Only compensate when the element's effective cascaded value of `prop`
                // actually diverged between original and current styles; never blindly promote
                // a losing inline declaration to `!important`.
                let orig_eff = if is_tf {
                    resolve_local_static_prop_value(node, "transform", css, false)
                        .or_else(|| {
                            resolve_local_static_prop_value(node, "-webkit-transform", css, false)
                        })
                        .or_else(|| node.attribute("transform").map(str::to_owned))
                        .unwrap_or_else(|| "none".to_owned())
                } else {
                    resolve_static_prop_value(node, prop, css)
                        .unwrap_or_else(|| svg_initial_css_prop_value(prop).to_owned())
                };
                let cur_eff = if is_tf {
                    resolve_local_static_prop_value_with_styles(
                        node,
                        "transform",
                        css,
                        false,
                        Some(emitted_styles),
                    )
                    .or_else(|| {
                        resolve_local_static_prop_value_with_styles(
                            node,
                            "-webkit-transform",
                            css,
                            false,
                            Some(emitted_styles),
                        )
                    })
                    .map(|(v, _)| v)
                    .or_else(|| node.attribute("transform").map(str::to_owned))
                    .unwrap_or_else(|| "none".to_owned())
                } else {
                    resolve_static_prop_value_with_styles(node, prop, css, Some(emitted_styles))
                        .unwrap_or_else(|| svg_initial_css_prop_value(prop).to_owned())
                };
                // R38-07: Compare CSS values case-sensitively so case-sensitive SVG fragment
                // references (`url(#g)` vs `url(#G)`) and custom properties (`var(--Ink)`)
                // are never folded together.
                if orig_eff.trim() == cur_eff.trim() {
                    continue;
                }
                let need_imp = node_has_important_stylesheet_prop_with_styles(
                    node,
                    prop,
                    css,
                    Some(emitted_styles),
                );
                if is_tf {
                    let (tf_val, add_origin_box) = if let Some(css_tf) =
                        resolve_local_static_prop_value(node, "transform", css, false).or_else(
                            || {
                                resolve_local_static_prop_value(
                                    node,
                                    "-webkit-transform",
                                    css,
                                    false,
                                )
                            },
                        ) {
                        (css_tf, false)
                    } else if let Some(xml_tf) = node
                        .attribute("transform")
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !is_css_none_transform_keyword(s))
                    {
                        let m = parse_svg_transform_matrix(xml_tf);
                        (
                            format!(
                                "matrix({},{},{},{},{},{})",
                                fmt_num(m[0]),
                                fmt_num(m[1]),
                                fmt_num(m[2]),
                                fmt_num(m[3]),
                                fmt_num(m[4]),
                                fmt_num(m[5]),
                            ),
                            true,
                        )
                    } else {
                        ("none".to_owned(), false)
                    };
                    if let Some(existing) = decls.iter_mut().rev().find(|(p, _, _)| p == prop) {
                        if existing.1 != tf_val || existing.2 != need_imp {
                            existing.1 = tf_val;
                            existing.2 = need_imp;
                            changed = true;
                        }
                    } else {
                        decls.push((prop.clone(), tf_val, need_imp));
                        changed = true;
                    }
                    if add_origin_box {
                        if !decls.iter().any(|(p, _, _)| p == "transform-origin") {
                            decls.push(("transform-origin".to_owned(), "0 0".to_owned(), need_imp));
                        }
                        if !decls.iter().any(|(p, _, _)| p == "transform-box") {
                            decls.push(("transform-box".to_owned(), "view-box".to_owned(), need_imp));
                        }
                    }
                    continue;
                }
                if let Some(existing) = decls.iter_mut().rev().find(|(p, _, _)| p == prop) {
                    if existing.1 != orig_eff || existing.2 != need_imp {
                        existing.1 = orig_eff;
                        existing.2 = need_imp;
                        changed = true;
                    }
                } else {
                    decls.push((prop.clone(), orig_eff, need_imp));
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
        any_modified = true;
        cur = serialize(&decls);
    }
    let final_style = if any_modified {
        cur
    } else {
        initial_style.to_owned()
    };
    if final_style != orig_style {
        emitted_styles.insert(node.id(), final_style.clone());
    } else {
        emitted_styles.remove(&node.id());
    }
    final_style
}

fn neutral_css_value(
    prop: &str,
    sample_val: &str,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
) -> String {
    if prop == "transform" {
        if let Some(tf) = resolve_local_static_prop_value(node, "transform", css, true)
            .or_else(|| resolve_local_static_prop_value(node, "-webkit-transform", css, false))
            && !is_css_none_transform_keyword(tf.trim())
        {
            return tf;
        }
        return identity_css_transform_like(sample_val);
    }
    resolve_static_prop_value(node, prop, css)
        .unwrap_or_else(|| svg_initial_attr_value(prop).to_owned())
}

fn identity_css_transform_like(sample: &str) -> String {
    let funcs = parse_css_transform_functions(sample);
    if funcs.is_empty() {
        return "none".to_owned();
    }
    let mut parts = Vec::with_capacity(funcs.len());
    for (name, args) in funcs {
        let formatted: Vec<String> = (0..args.len().max(1))
            .map(|i| {
                let unit = if ((name == "rotate" || name == "rotatez") && i == 0)
                    || name.starts_with("skew")
                {
                    "deg"
                } else if args.get(i).is_some_and(|a| a.is_percent) {
                    "%"
                } else {
                    ""
                };
                let val = if (name == "rotate" || name == "rotatez") && i >= 1 {
                    args.get(i).map_or(0.0, |a| a.value)
                } else {
                    default_transform_arg(&name, i)
                };
                format!("{}{unit}", fmt_num(val))
            })
            .collect();
        parts.push(format!("{name}({})", formatted.join(",")));
    }
    parts.join(" ")
}

fn node_enclosing_view_box(node: Node<'_, '_>, root_vb: [f32; 4]) -> [f32; 4] {
    let mut chain: Vec<Node<'_, '_>> = Vec::new();
    let mut cur = node.parent_element();
    while let Some(p) = cur {
        chain.push(p);
        cur = p.parent_element();
    }
    let mut vb = Some(root_vb);
    for anc in chain.into_iter().rev() {
        vb = child_reliable_view_box(anc, vb, None).or(vb);
    }
    vb.unwrap_or(root_vb)
}

fn resolve_stroke_box_inflation(
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
) -> f32 {
    let has_stroke = overrides
        .get("stroke")
        .cloned()
        .or_else(|| resolve_static_prop_value(node, "stroke", css))
        .is_some_and(|s| {
            let t = s.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("none")
        });
    if !has_stroke {
        return 0.0;
    }
    let sw = match overrides
        .get("stroke-width")
        .cloned()
        .or_else(|| resolve_static_prop_value(node, "stroke-width", css))
    {
        None => 1.0,
        Some(raw) => {
            let trimmed = raw.trim();
            if let Some(pct) = trimmed.strip_suffix('%') {
                pct.trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|val| {
                        let diag = view_box[2].d_hypot(view_box[3]) / std::f32::consts::SQRT_2;
                        val / 100.0 * diag
                    })
                    .unwrap_or(0.0)
            } else {
                parse_css_abs_length_px(trimmed).unwrap_or(0.0)
            }
        }
    };
    if sw.is_finite() && sw > 0.0 {
        sw * 0.5
    } else {
        0.0
    }
}

fn segment_stroke_box_transformed(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    cap: &str,
    pad: f32,
    mat: [f32; 6],
) -> BBox {
    let pad_x = (mat[0] * pad).d_hypot(mat[2] * pad);
    let pad_y = (mat[1] * pad).d_hypot(mat[3] * pad);
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = dx.d_hypot(dy);
    if len <= 1e-6 {
        let (tx, ty) = mat_point(mat, x1, y1);
        if cap.eq_ignore_ascii_case("round") {
            return BBox {
                min_x: tx - pad_x,
                min_y: ty - pad_y,
                max_x: tx + pad_x,
                max_y: ty + pad_y,
            };
        }
        if cap.eq_ignore_ascii_case("square") {
            let mut b = BBox::empty();
            for (px, py) in [
                (x1 - pad, y1 - pad),
                (x1 + pad, y1 - pad),
                (x1 - pad, y1 + pad),
                (x1 + pad, y1 + pad),
            ] {
                let (wx, wy) = mat_point(mat, px, py);
                b.include_point(wx, wy);
            }
            return b;
        }
        return BBox {
            min_x: tx,
            min_y: ty,
            max_x: tx,
            max_y: ty,
        };
    }
    if cap.eq_ignore_ascii_case("round") {
        let (wx1, wy1) = mat_point(mat, x1, y1);
        let (wx2, wy2) = mat_point(mat, x2, y2);
        return BBox {
            min_x: wx1.min(wx2) - pad_x,
            min_y: wy1.min(wy2) - pad_y,
            max_x: wx1.max(wx2) + pad_x,
            max_y: wy1.max(wy2) + pad_y,
        };
    }
    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy * pad;
    let ny = ux * pad;
    let (ax, ay, bx, by) = if cap.eq_ignore_ascii_case("square") {
        (x1 - ux * pad, y1 - uy * pad, x2 + ux * pad, y2 + uy * pad)
    } else {
        (x1, y1, x2, y2)
    };
    let mut b = BBox::empty();
    for (px, py) in [
        (ax + nx, ay + ny),
        (ax - nx, ay - ny),
        (bx + nx, by + ny),
        (bx - nx, by - ny),
    ] {
        let (wx, wy) = mat_point(mat, px, py);
        b.include_point(wx, wy);
    }
    b
}

fn line_stroke_box_transformed(
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    pad: f32,
    mat: [f32; 6],
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
) -> BBox {
    let vw = view_box[2];
    let vh = view_box[3];
    let x1 = attr_or_override(node, overrides, "x1")
        .and_then(|s| parse_geom_len(s, vw))
        .unwrap_or(0.0);
    let y1 = attr_or_override(node, overrides, "y1")
        .and_then(|s| parse_geom_len(s, vh))
        .unwrap_or(0.0);
    let x2 = attr_or_override(node, overrides, "x2")
        .and_then(|s| parse_geom_len(s, vw))
        .unwrap_or(0.0);
    let y2 = attr_or_override(node, overrides, "y2")
        .and_then(|s| parse_geom_len(s, vh))
        .unwrap_or(0.0);
    let cap = overrides
        .get("stroke-linecap")
        .cloned()
        .or_else(|| resolve_static_prop_value(node, "stroke-linecap", css))
        .unwrap_or_else(|| "butt".to_owned());
    segment_stroke_box_transformed(x1, y1, x2, y2, &cap, pad, mat)
}

fn is_node_or_ancestor_discarded(
    node: Node<'_, '_>,
    time: f32,
    smil_targets: &HashMap<NodeId, Vec<(usize, Node<'_, '_>)>>,
    schedule: &SmilSchedule,
) -> bool {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n.is_element() && is_discarded_at(n, time, smil_targets, schedule) {
            return true;
        }
        cur = n.parent_element();
    }
    false
}

fn open_polyline_points(
    node: Node<'_, '_>,
    overrides: &HashMap<String, String>,
    view_box: [f32; 4],
) -> Option<Vec<(Vec<(f32, f32)>, bool)>> {
    let tag = node.tag_name().name();
    if tag == "rect" {
        let x = attr_or_override(node, overrides, "x")
            .and_then(|s| parse_geom_len(s, view_box[2]))
            .unwrap_or(0.0);
        let y = attr_or_override(node, overrides, "y")
            .and_then(|s| parse_geom_len(s, view_box[3]))
            .unwrap_or(0.0);
        let w = attr_or_override(node, overrides, "width")
            .and_then(|s| parse_geom_len(s, view_box[2]))
            .unwrap_or(0.0);
        let h = attr_or_override(node, overrides, "height")
            .and_then(|s| parse_geom_len(s, view_box[3]))
            .unwrap_or(0.0);
        let rx = attr_or_override(node, overrides, "rx")
            .and_then(|s| parse_geom_len(s, view_box[2]))
            .unwrap_or(0.0);
        let ry = attr_or_override(node, overrides, "ry")
            .and_then(|s| parse_geom_len(s, view_box[3]))
            .unwrap_or(0.0);
        if w > 0.0 && h > 0.0 && rx <= 0.0 && ry <= 0.0 {
            return Some(vec![(
                vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)],
                true,
            )]);
        }
        return None;
    }
    if tag == "polyline" || tag == "polygon" {
        let nums = attr_or_override(node, overrides, "points").map(parse_number_list)?;
        let pts: Vec<(f32, f32)> = nums.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])).collect();
        return (pts.len() >= 2).then_some(vec![(pts, tag == "polygon")]);
    }
    if tag == "path" {
        let d = attr_or_override(node, overrides, "d")?;
        if d.as_bytes()
            .iter()
            .any(|&b| matches!(b, b'C' | b'c' | b'S' | b's' | b'Q' | b'q' | b'T' | b't' | b'A' | b'a'))
        {
            return None;
        }
        let subs = flatten_svg_subpaths_with_closed(d);
        if subs.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(subs.len());
        for (mut pts, closed) in subs {
            if closed
                && pts.len() >= 3
                && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
                && (first.0 - last.0).abs() <= 1e-4
                && (first.1 - last.1).abs() <= 1e-4
            {
                pts.pop();
            }
            if pts.len() < 2 {
                return None;
            }
            out.push((pts, closed));
        }
        return Some(out);
    }
    None
}

fn open_polyline_stroke_box_transformed(
    pts: &[(f32, f32)],
    closed: bool,
    cap: &str,
    join: &str,
    miter_limit: f32,
    pad: f32,
    mat: [f32; 6],
) -> BBox {
    // Collapse consecutive zero-length duplicate vertices so segment tangents are well-defined.
    let mut clean: Vec<(f32, f32)> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_none_or(|&(lx, ly)| (p.0 - lx).d_hypot(p.1 - ly) > 1e-6)
        {
            clean.push(p);
        }
    }
    if closed
        && clean.len() > 2
        && let (Some(&first), Some(&last)) = (clean.first(), clean.last())
        && (first.0 - last.0).d_hypot(first.1 - last.1) <= 1e-6
    {
        clean.pop();
    }
    if clean.len() < 2 {
        let p = pts[0];
        return segment_stroke_box_transformed(p.0, p.1, p.0, p.1, cap, pad, mat);
    }
    if !closed && clean.len() == 2 {
        return segment_stroke_box_transformed(
            clean[0].0,
            clean[0].1,
            clean[1].0,
            clean[1].1,
            cap,
            pad,
            mat,
        );
    }

    let mut b = BBox::empty();
    let seg_count = if closed { clean.len() } else { clean.len() - 1 };
    let mut dirs: Vec<((f32, f32), (f32, f32))> = Vec::with_capacity(seg_count);
    for k in 0..seg_count {
        let a = clean[k];
        let c = clean[(k + 1) % clean.len()];
        let dx = c.0 - a.0;
        let dy = c.1 - a.1;
        let len = dx.d_hypot(dy);
        let ux = dx / len;
        let uy = dy / len;
        let nx = -uy;
        let ny = ux;
        dirs.push(((ux, uy), (nx, ny)));
        for (px, py) in [
            (a.0 + nx * pad, a.1 + ny * pad),
            (a.0 - nx * pad, a.1 - ny * pad),
            (c.0 + nx * pad, c.1 + ny * pad),
            (c.0 - nx * pad, c.1 - ny * pad),
        ] {
            let (wx, wy) = mat_point(mat, px, py);
            b.include_point(wx, wy);
        }
    }

    // Endpoints: `butt` is already bounded by the segment edge quads above.
    if !closed {
        let include_cap = |b: &mut BBox, end_pt: (f32, f32), out_u: (f32, f32), n: (f32, f32)| {
            if cap.eq_ignore_ascii_case("round") {
                // Exact bounding box of the outward semicircle `P + pad*(cos t * out_u + sin t * n)`
                // for `t in [-pi/2, pi/2]` under affine matrix `mat`.
                let (wx, wy) = mat_point(mat, end_pt.0, end_pt.1);
                let (ax, ay) = mat_vec(mat, out_u.0 * pad, out_u.1 * pad);
                let (bx, by) = mat_vec(mat, n.0 * pad, n.1 * pad);
                let rx = ax.d_hypot(bx);
                let ry = ay.d_hypot(by);
                let mut x_lo = (wx - bx).min(wx + bx);
                let mut x_hi = (wx - bx).max(wx + bx);
                if ax >= 0.0 {
                    x_hi = x_hi.max(wx + rx);
                }
                if ax <= 0.0 {
                    x_lo = x_lo.min(wx - rx);
                }
                let mut y_lo = (wy - by).min(wy + by);
                let mut y_hi = (wy - by).max(wy + by);
                if ay >= 0.0 {
                    y_hi = y_hi.max(wy + ry);
                }
                if ay <= 0.0 {
                    y_lo = y_lo.min(wy - ry);
                }
                b.include_point(x_lo, y_lo);
                b.include_point(x_hi, y_hi);
            } else if cap.eq_ignore_ascii_case("square") {
                let ext_x = end_pt.0 + out_u.0 * pad;
                let ext_y = end_pt.1 + out_u.1 * pad;
                for (px, py) in [
                    (ext_x + n.0 * pad, ext_y + n.1 * pad),
                    (ext_x - n.0 * pad, ext_y - n.1 * pad),
                ] {
                    let (wx, wy) = mat_point(mat, px, py);
                    b.include_point(wx, wy);
                }
            }
        };
        include_cap(&mut b, clean[0], (-dirs[0].0.0, -dirs[0].0.1), dirs[0].1);
        include_cap(
            &mut b,
            clean[seg_count],
            dirs[seg_count - 1].0,
            dirs[seg_count - 1].1,
        );
    }

    // Interior (and closing) joins: `bevel` is already bounded by the adjacent segment corners above.
    let is_round_join = join.eq_ignore_ascii_case("round");
    let is_miter_join = !is_round_join && !join.eq_ignore_ascii_case("bevel");
    let ml = if miter_limit.is_finite() && miter_limit > 0.0 {
        miter_limit
    } else {
        4.0
    };
    let join_start = if closed { 0 } else { 1 };
    for k in join_start..seg_count {
        let v = clean[k];
        let prev_idx = if k == 0 { seg_count - 1 } else { k - 1 };
        let (u_in, n_in) = dirs[prev_idx];
        let (u_out, n_out) = dirs[k];
        let cross = u_in.0 * u_out.1 - u_in.1 * u_out.0;
        let dot = u_in.0 * u_out.0 + u_in.1 * u_out.1;
        // R36-07: Same-direction collinear interior vertex creates no join geometry.
        if cross.abs() <= 1e-6 && dot > 0.0 {
            continue;
        }
        if is_round_join {
            // Exact extrema of the transformed outer circular arc of radius `pad` around `v`.
            let ax = mat[2].d_atan2(mat[0]);
            let ay = mat[3].d_atan2(mat[1]);
            let candidates = [
                ax,
                ax + std::f32::consts::PI,
                ay,
                ay + std::f32::consts::PI,
            ];
            let (s_outer, foldback) = if cross.abs() <= 1e-6 {
                (0.0, true)
            } else if cross > 0.0 {
                (-1.0, false)
            } else {
                (1.0, false)
            };
            let o1 = (s_outer * n_in.0, s_outer * n_in.1);
            let o2 = (s_outer * n_out.0, s_outer * n_out.1);
            for theta in candidates {
                let (sin_t, cos_t) = theta.d_sin_cos();
                let on_arc = if foldback {
                    cos_t * u_in.0 + sin_t * u_in.1 >= -1e-6
                } else if cross > 0.0 {
                    o1.0 * sin_t - o1.1 * cos_t >= -1e-6 && cos_t * o2.1 - sin_t * o2.0 >= -1e-6
                } else {
                    o1.0 * sin_t - o1.1 * cos_t <= 1e-6 && cos_t * o2.1 - sin_t * o2.0 <= 1e-6
                };
                if on_arc {
                    let (wx, wy) = mat_point(mat, v.0 + cos_t * pad, v.1 + sin_t * pad);
                    b.include_point(wx, wy);
                }
            }
        } else if is_miter_join && cross.abs() > 1e-6 {
            let s = if cross > 0.0 { -1.0 } else { 1.0 };
            let o1 = (s * n_in.0, s * n_in.1);
            let o2 = (s * n_out.0, s * n_out.1);
            let denom = 1.0 + o1.0 * o2.0 + o1.1 * o2.1;
            if denom > 1e-6 && (2.0 / denom).sqrt() <= ml {
                let scale = pad / denom;
                let mx = v.0 + (o1.0 + o2.0) * scale;
                let my = v.1 + (o1.1 + o2.1) * scale;
                let (wx, wy) = mat_point(mat, mx, my);
                b.include_point(wx, wy);
            }
        }
    }
    b
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParsedViewBox {
    Missing,
    Invalid,
    ZeroDisabled,
    Valid([f32; 4]),
}

/// Strictly parses an SVG `viewBox` attribute: requires exactly 4 finite SVG numbers
/// separated by whitespace and/or at most one comma. Negative width/height is invalid;
/// zero width/height disables rendering per SVG.
fn parse_strict_viewbox_str(raw: &str) -> ParsedViewBox {
    let s = raw.trim();
    if s.is_empty() {
        return ParsedViewBox::Invalid;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut nums = [0.0_f32; 4];
    let mut count = 0usize;
    while i < bytes.len() {
        if count == 4 {
            return ParsedViewBox::Invalid;
        }
        let start = i;
        if matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let mut has_digit = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                has_digit = true;
                i += 1;
            }
        }
        if !has_digit {
            return ParsedViewBox::Invalid;
        }
        if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
                i += 1;
            }
            let mut exp_digits = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                exp_digits = true;
                i += 1;
            }
            if !exp_digits {
                return ParsedViewBox::Invalid;
            }
        }
        let Ok(v) = s[start..i].parse::<f32>() else {
            return ParsedViewBox::Invalid;
        };
        if !v.is_finite() {
            return ParsedViewBox::Invalid;
        }
        nums[count] = v;
        count += 1;
        let mut saw_ws = false;
        let mut saw_comma = false;
        while i < bytes.len() {
            if bytes[i].is_ascii_whitespace() {
                saw_ws = true;
                i += 1;
            } else if bytes[i] == b',' && !saw_comma {
                saw_comma = true;
                i += 1;
            } else {
                break;
            }
        }
        if i < bytes.len() && !saw_ws && !saw_comma {
            return ParsedViewBox::Invalid;
        }
        if i == bytes.len() && saw_comma {
            return ParsedViewBox::Invalid;
        }
    }
    if count != 4 || nums[2] < 0.0 || nums[3] < 0.0 {
        return ParsedViewBox::Invalid;
    }
    if nums[2] == 0.0 || nums[3] == 0.0 {
        return ParsedViewBox::ZeroDisabled;
    }
    ParsedViewBox::Valid(nums)
}

fn parse_node_viewbox(
    node: Node<'_, '_>,
    overrides: Option<&HashMap<String, String>>,
) -> ParsedViewBox {
    let Some(vb_raw) = overrides
        .and_then(|ov| ov.get("viewBox").map(String::as_str))
        .or_else(|| node.attribute("viewBox"))
    else {
        return ParsedViewBox::Missing;
    };
    parse_strict_viewbox_str(vb_raw)
}

fn compute_viewport_viewbox_matrix(
    vb: [f32; 4],
    vp_w: f32,
    vp_h: f32,
    par: Option<&str>,
) -> [f32; 6] {
    let [vx, vy, vw, vh] = vb;
    if vw <= 0.0 || vh <= 0.0 || vp_w <= 0.0 || vp_h <= 0.0 {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let mut tokens = par.unwrap_or("xMidYMid meet").split_whitespace();
    let mut align = tokens.next().unwrap_or("xMidYMid");
    if align.eq_ignore_ascii_case("defer") {
        align = tokens.next().unwrap_or("xMidYMid");
    }
    let meet_or_slice = tokens.next().unwrap_or("meet");
    if align.eq_ignore_ascii_case("none") {
        let sx = vp_w / vw;
        let sy = vp_h / vh;
        return [sx, 0.0, 0.0, sy, -vx * sx, -vy * sy];
    }
    let slice = meet_or_slice.eq_ignore_ascii_case("slice");
    let sx = vp_w / vw;
    let sy = vp_h / vh;
    let scale = if slice { sx.max(sy) } else { sx.min(sy) };
    let lower = align.to_ascii_lowercase();
    let xf = if lower.starts_with("xmin") {
        0.0
    } else if lower.starts_with("xmax") {
        1.0
    } else {
        0.5
    };
    let yf = if lower.ends_with("ymin") {
        0.0
    } else if lower.ends_with("ymax") {
        1.0
    } else {
        0.5
    };
    let tx = xf * (vp_w - vw * scale) - vx * scale;
    let ty = yf * (vp_h - vh * scale) - vy * scale;
    [scale, 0.0, 0.0, scale, tx, ty]
}

#[derive(Clone, Copy)]
struct AnimRefBoxCtx<'a, 'input> {
    time: f32,
    smil_targets: &'a HashMap<NodeId, Vec<(usize, Node<'a, 'input>)>>,
    schedule: &'a SmilSchedule,
    inherited_stroke: &'a InheritedStroke,
}

fn resolve_node_inherited_stroke(
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    overrides: &HashMap<String, String>,
    inherited_stroke: &InheritedStroke,
) -> InheritedStroke {
    let apply_kw = |val: &str, inherited: Option<&str>, initial: &str| -> Option<String> {
        let trimmed = val.trim();
        // R37-06 / R38-06: All stroke properties tracked here are inherited CSS properties;
        // `inherit`, `unset`, `revert`, and `revert-layer` inherit the parent computed value
        // when no UA stylesheet overrides them, while `initial` resets explicitly to the SVG
        // initial value so `<use>` targets do not fall back to `<defs>` ancestor stroke attrs.
        if trimmed.eq_ignore_ascii_case("inherit")
            || trimmed.eq_ignore_ascii_case("unset")
            || trimmed.eq_ignore_ascii_case("revert")
            || trimmed.eq_ignore_ascii_case("revert-layer")
        {
            inherited.map(str::to_owned)
        } else if trimmed.eq_ignore_ascii_case("initial") {
            Some(initial.to_owned())
        } else {
            Some(trimmed.to_owned())
        }
    };
    let resolve_one = |prop: &str, inherited: Option<&str>, initial: &str| -> Option<String> {
        if let Some(ov) = overrides.get(prop) {
            return apply_kw(ov, inherited, initial);
        }
        if let Some(local) = resolve_local_static_prop_value(node, prop, css, true) {
            return apply_kw(&local, inherited, initial);
        }
        inherited.map(str::to_owned)
    };
    InheritedStroke {
        stroke: resolve_one("stroke", inherited_stroke.stroke.as_deref(), "none"),
        stroke_width: resolve_one("stroke-width", inherited_stroke.stroke_width.as_deref(), "1"),
        stroke_linecap: resolve_one(
            "stroke-linecap",
            inherited_stroke.stroke_linecap.as_deref(),
            "butt",
        ),
        stroke_linejoin: resolve_one(
            "stroke-linejoin",
            inherited_stroke.stroke_linejoin.as_deref(),
            "miter",
        ),
        stroke_miterlimit: resolve_one(
            "stroke-miterlimit",
            inherited_stroke.stroke_miterlimit.as_deref(),
            "4",
        ),
    }
}

fn build_ref_box_overrides(
    overrides: &HashMap<String, String>,
    stroke: &InheritedStroke,
) -> HashMap<String, String> {
    let mut m = overrides.clone();
    if let Some(ref v) = stroke.stroke {
        m.insert("stroke".to_owned(), v.clone());
    }
    if let Some(ref v) = stroke.stroke_width {
        m.insert("stroke-width".to_owned(), v.clone());
    }
    if let Some(ref v) = stroke.stroke_linecap {
        m.insert("stroke-linecap".to_owned(), v.clone());
    }
    if let Some(ref v) = stroke.stroke_linejoin {
        m.insert("stroke-linejoin".to_owned(), v.clone());
    }
    if let Some(ref v) = stroke.stroke_miterlimit {
        m.insert("stroke-miterlimit".to_owned(), v.clone());
    }
    m
}

fn is_leaf_shape_tag(tag: &str) -> bool {
    matches!(
        tag,
        "path" | "circle" | "ellipse" | "rect" | "line" | "polyline" | "polygon"
    )
}

fn resolve_use_href_target<'a, 'input>(
    node: Node<'a, 'input>,
    overrides: &HashMap<String, String>,
) -> Option<Node<'a, 'input>> {
    let raw_href = overrides
        .get("href")
        .or_else(|| overrides.get("xlink:href"))
        .map(String::as_str)
        .or_else(|| node.attribute("href"))
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
        .or_else(|| node.attribute("xlink:href"))?;
    let id = raw_href.trim().strip_prefix('#')?;
    if id.is_empty() {
        return None;
    }
    node.document()
        .descendants()
        .find(|n| n.is_element() && n.attribute("id") == Some(id))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct RefBoxCacheKey {
    node: NodeId,
    include_stroke: bool,
    view_box: [u32; 4],
    stroke: Option<InheritedStroke>,
    use_vp: Option<(Option<u32>, Option<u32>)>,
}

fn node_passes_conditional_processing(node: Node<'_, '_>) -> bool {
    if node.attribute("requiredExtensions").is_some() {
        return false;
    }
    if node
        .attribute("requiredFeatures")
        .is_some_and(|v| !crate::svg_lower::required_features_supported(v))
    {
        return false;
    }
    if node.attribute("systemLanguage").is_some_and(|v| {
        !v.split(',').any(|lang| {
            let t = lang.trim();
            t.eq_ignore_ascii_case("en")
                || (t.len() >= 3
                    && t.as_bytes()[..2].eq_ignore_ascii_case(b"en")
                    && t.as_bytes()[2] == b'-')
        })
    }) {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn eval_node_bbox_for_ref_box<'a, 'input>(
    node: Node<'a, 'input>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    acc_mat: [f32; 6],
    include_stroke: bool,
    apply_own_transform: bool,
    own_overrides: Option<&HashMap<String, String>>,
    inherited_stroke: &InheritedStroke,
    anim_ctx: Option<AnimRefBoxCtx<'a, 'input>>,
    use_visited: &mut HashSet<NodeId>,
    use_vp_override: Option<(Option<f32>, Option<f32>)>,
    own_rb_cache: &mut HashMap<RefBoxCacheKey, (f32, f32, f32, f32)>,
    depth: usize,
) -> Option<BBox> {
    if depth > MAX_SVG_DOM_DEPTH {
        return None;
    }
    let tag = node.tag_name().name();
    if matches!(
        tag,
        "defs"
            | "clipPath"
            | "mask"
            | "title"
            | "desc"
            | "style"
            | "pattern"
            | "filter"
            | "marker"
            | "metadata"
    ) || ANIMATION_TAGS.contains(&tag)
        || (tag == "symbol" && use_vp_override.is_none())
        || !node_passes_conditional_processing(node)
    {
        return None;
    }
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    if !apply_own_transform {
        let empty = HashMap::new();
        let ov = own_overrides.unwrap_or(&empty);
        if is_leaf_shape_tag(tag) {
            if include_stroke {
                let pad = resolve_stroke_box_inflation(node, css, view_box, ov);
                if pad > 0.0 {
                    if tag == "line" {
                        return Some(line_stroke_box_transformed(
                            node, css, pad, acc_mat, view_box, ov,
                        ));
                    }
                    if let Some(subpaths) = open_polyline_points(node, ov, view_box) {
                        let cap = ov
                            .get("stroke-linecap")
                            .cloned()
                            .or_else(|| resolve_static_prop_value(node, "stroke-linecap", css))
                            .unwrap_or_else(|| "butt".to_owned());
                        let join = ov
                            .get("stroke-linejoin")
                            .cloned()
                            .or_else(|| resolve_static_prop_value(node, "stroke-linejoin", css))
                            .unwrap_or_else(|| "miter".to_owned());
                        let miter_limit = ov
                            .get("stroke-miterlimit")
                            .cloned()
                            .or_else(|| resolve_static_prop_value(node, "stroke-miterlimit", css))
                            .and_then(|s| s.trim().parse::<f32>().ok())
                            .unwrap_or(4.0);
                        let mut union = BBox::empty();
                        for (pts, closed) in subpaths {
                            union.merge(open_polyline_stroke_box_transformed(
                                &pts,
                                closed,
                                &cap,
                                &join,
                                miter_limit,
                                pad,
                                acc_mat,
                            ));
                        }
                        if union.is_valid() {
                            return Some(union);
                        }
                    }
                }
                let b = shape_world_bbox_with_overrides(node, acc_mat, view_box, Some(ov))?;
                if pad > 0.0 {
                    let pad_x = (acc_mat[0] * pad).d_hypot(acc_mat[2] * pad);
                    let pad_y = (acc_mat[1] * pad).d_hypot(acc_mat[3] * pad);
                    return Some(BBox {
                        min_x: b.min_x - pad_x,
                        min_y: b.min_y - pad_y,
                        max_x: b.max_x + pad_x,
                        max_y: b.max_y + pad_y,
                    });
                }
                return Some(b);
            }
            return shape_world_bbox_with_overrides(node, acc_mat, view_box, Some(ov));
        }
        if tag == "use" {
            let target = resolve_use_href_target(node, ov)?;
            if !use_visited.insert(target.id()) {
                return None;
            }
            let ux = attr_or_override(node, ov, "x")
                .and_then(|s| parse_geom_len(s, view_box[2]))
                .unwrap_or(0.0);
            let uy = attr_or_override(node, ov, "y")
                .and_then(|s| parse_geom_len(s, view_box[3]))
                .unwrap_or(0.0);
            let use_mat = if ux.abs() > 1e-6 || uy.abs() > 1e-6 {
                mat_mul(acc_mat, [1.0, 0.0, 0.0, 1.0, ux, uy])
            } else {
                acc_mat
            };
            let use_w = attr_or_override(node, ov, "width")
                .and_then(|s| parse_geom_len(s, view_box[2]));
            let use_h = attr_or_override(node, ov, "height")
                .and_then(|s| parse_geom_len(s, view_box[3]));
            let shadow_stroke = InheritedStroke {
                stroke: Some(
                    inherited_stroke
                        .stroke
                        .clone()
                        .unwrap_or_else(|| "none".to_owned()),
                ),
                stroke_width: Some(
                    inherited_stroke
                        .stroke_width
                        .clone()
                        .unwrap_or_else(|| "1".to_owned()),
                ),
                stroke_linecap: Some(
                    inherited_stroke
                        .stroke_linecap
                        .clone()
                        .unwrap_or_else(|| "butt".to_owned()),
                ),
                stroke_linejoin: Some(
                    inherited_stroke
                        .stroke_linejoin
                        .clone()
                        .unwrap_or_else(|| "miter".to_owned()),
                ),
                stroke_miterlimit: Some(
                    inherited_stroke
                        .stroke_miterlimit
                        .clone()
                        .unwrap_or_else(|| "4".to_owned()),
                ),
            };
            let res = eval_node_bbox_for_ref_box(
                target,
                css,
                view_box,
                use_mat,
                include_stroke,
                true,
                None,
                &shadow_stroke,
                anim_ctx,
                use_visited,
                Some((use_w, use_h)),
                own_rb_cache,
                depth + 1,
            );
            use_visited.remove(&target.id());
            return res;
        }
        let mut container_mat = acc_mat;
        let mut child_vb = if use_vp_override.is_some() {
            view_box
        } else {
            child_reliable_view_box(node, Some(view_box), own_overrides).unwrap_or(view_box)
        };
        let establish_viewport = (tag == "svg" && (depth > 0 || use_vp_override.is_some()))
            || (tag == "symbol" && use_vp_override.is_some());
        if establish_viewport {
            let sx = attr_or_override(node, ov, "x")
                .and_then(|s| parse_geom_len(s, view_box[2]))
                .unwrap_or(0.0);
            let sy = attr_or_override(node, ov, "y")
                .and_then(|s| parse_geom_len(s, view_box[3]))
                .unwrap_or(0.0);
            if sx.abs() > 1e-6 || sy.abs() > 1e-6 {
                container_mat = mat_mul(container_mat, [1.0, 0.0, 0.0, 1.0, sx, sy]);
            }
            let (use_w, use_h) = use_vp_override.unwrap_or((None, None));
            let vp_w = use_w
                .or_else(|| {
                    attr_or_override(node, ov, "width")
                        .and_then(|s| parse_geom_len(s, view_box[2]))
                })
                .unwrap_or(view_box[2]);
            let vp_h = use_h
                .or_else(|| {
                    attr_or_override(node, ov, "height")
                        .and_then(|s| parse_geom_len(s, view_box[3]))
                })
                .unwrap_or(view_box[3]);
            if vp_w <= 0.0 || vp_h <= 0.0 {
                return None;
            }
            match parse_node_viewbox(node, own_overrides) {
                ParsedViewBox::ZeroDisabled => return None,
                ParsedViewBox::Valid(vb) => {
                    let vp_mat = compute_viewport_viewbox_matrix(
                        vb,
                        vp_w,
                        vp_h,
                        attr_or_override(node, ov, "preserveAspectRatio"),
                    );
                    container_mat = mat_mul(container_mat, vp_mat);
                    child_vb = vb;
                }
                ParsedViewBox::Missing | ParsedViewBox::Invalid => {
                    child_vb = [0.0, 0.0, vp_w, vp_h];
                }
            }
        }
        let mut union = BBox::empty();
        for child in node.children().filter(|c| c.is_element()) {
            if tag == "switch"
                && (!node_passes_conditional_processing(child)
                    || anim_ctx.is_some_and(|ctx| {
                        is_discarded_at(child, ctx.time, ctx.smil_targets, ctx.schedule)
                    }))
            {
                continue;
            }
            if let Some(cb) = eval_node_bbox_for_ref_box(
                child,
                css,
                child_vb,
                container_mat,
                include_stroke,
                true,
                None,
                inherited_stroke,
                anim_ctx,
                use_visited,
                None,
                own_rb_cache,
                depth + 1,
            ) {
                union.merge(cb);
            }
            if tag == "switch" {
                break;
            }
        }
        return union.is_valid().then_some(union);
    }

    // Descendant node: evaluate animated non-transform properties, check `display: none`,
    // resolve stroke inheritance and effective local transform at `time`, then compose into `acc_mat`.
    let mut smil_attr_contribs: HashMap<String, Vec<SmilTransformContrib>> = HashMap::new();
    let mut smil_transform_contribs: Vec<SmilTransformContrib> = Vec::new();
    let mut smil_motion_contribs: Vec<SmilTransformContrib> = Vec::new();
    if let Some(ctx) = anim_ctx
        && is_discarded_at(node, ctx.time, ctx.smil_targets, ctx.schedule)
    {
        return None;
    }
    if let Some(ctx) = anim_ctx
        && let Some(tracks) = ctx.smil_targets.get(&node.id())
    {
        for &(doc_order, child) in tracks {
            if is_node_or_ancestor_discarded(child, ctx.time, ctx.smil_targets, ctx.schedule) {
                continue;
            }
            if let Some(track) = parse_smil_track(child, ctx.schedule) {
                if let Some(path_d) = &track.motion_path {
                    let live_mpath_d = resolve_mpath_d_at(
                        child,
                        ctx.time,
                        css,
                        ctx.smil_targets,
                        ctx.schedule,
                        view_box,
                    );
                    let eff_path_d = live_mpath_d.as_deref().unwrap_or(path_d.as_str());
                    if let Some((is_active, started_at, t, cycle_idx)) =
                        track.timing.eval_smil_with_cycle(ctx.time)
                        && let Some((mut x, mut y, tangent_deg)) =
                            sample_motion_track_at(&track, eff_path_d, t)
                    {
                        if track.accumulate_sum
                            && cycle_idx > 0
                            && let Some((ex, ey, _)) =
                                sample_motion_track_at(&track, eff_path_d, 1.0)
                        {
                            x += ex * cycle_idx as f32;
                            y += ey * cycle_idx as f32;
                        }
                        smil_motion_contribs.push(SmilTransformContrib {
                            is_active,
                            started_at,
                            doc_order,
                            additive_sum: track.additive_sum,
                            to_only_progress: None,
                            value: format_motion_transform(x, y, tangent_deg, track.motion_rotate),
                        });
                    }
                } else if track.values.len() == 2 && track.values[0].is_empty() {
                    if let Some((is_active, started_at, t)) = track.timing.eval_smil(ctx.time) {
                        let prog = smil_segment_progress(&track, t);
                        if let Some(kind) = &track.transform_type {
                            smil_transform_contribs.push(SmilTransformContrib {
                                is_active,
                                started_at,
                                doc_order,
                                additive_sum: false,
                                to_only_progress: Some(prog),
                                value: format_smil_transform(kind, &track.values[1]),
                            });
                        } else {
                            smil_attr_contribs
                                .entry(track.attr.clone())
                                .or_default()
                                .push(SmilTransformContrib {
                                    is_active,
                                    started_at,
                                    doc_order,
                                    additive_sum: false,
                                    to_only_progress: Some(prog),
                                    value: track.values[1].clone(),
                                });
                        }
                    }
                } else if let Some((is_active, started_at, val)) = {
                    let base_val = if let Some(kind) = &track.transform_type {
                        if kind.eq_ignore_ascii_case("scale") {
                            "1".to_owned()
                        } else {
                            "0".to_owned()
                        }
                    } else {
                        smil_base_attr_value(node, track.attr.as_str(), css)
                    };
                    let smil_vb = smil_attr_ref_box(node, view_box);
                    evaluate_smil_track_timed(&track, ctx.time, Some(base_val.as_str()), smil_vb)
                } {
                    if let Some(kind) = &track.transform_type {
                        let formatted = format_smil_transform(kind, &val);
                        smil_transform_contribs.push(SmilTransformContrib {
                            is_active,
                            started_at,
                            doc_order,
                            additive_sum: track.additive_sum,
                            to_only_progress: None,
                            value: formatted,
                        });
                    } else {
                        smil_attr_contribs
                            .entry(track.attr.clone())
                            .or_default()
                            .push(SmilTransformContrib {
                                is_active,
                                started_at,
                                doc_order,
                                additive_sum: track.additive_sum,
                                to_only_progress: None,
                                value: val,
                            });
                    }
                }
            }
        }
    }

    let smil_vb = smil_attr_ref_box(node, view_box);
    let mut child_overrides: HashMap<String, String> = smil_attr_contribs
        .into_iter()
        .filter(|(k, _)| !node_has_important_css_prop(node, k, css))
        .map(|(k, mut contribs)| {
            let resolved = resolve_smil_attr_contribs(k.as_str(), &mut contribs, smil_vb, || {
                smil_base_attr_value(node, k.as_str(), css)
            });
            (k, resolved)
        })
        .collect();
    let (css_anims, mut css_origin, css_tbox) = resolve_element_css(node, css);
    if let Some(ctx) = anim_ctx {
        let pre_anim_stroke =
            resolve_node_inherited_stroke(node, css, &child_overrides, inherited_stroke);
        let mut anim_base_overrides = build_ref_box_overrides(&child_overrides, &pre_anim_stroke);
        for anim in &css_anims {
            let Some(frames) = css.keyframes.get(&anim.name) else {
                continue;
            };
            let evaluated = evaluate_css_animation_pass(
                anim,
                frames,
                ctx.time,
                node,
                css,
                css_tbox,
                view_box,
                &anim_base_overrides,
                None,
                false,
            );
            for (prop, value) in evaluated {
                if prop == "transform-origin" || prop == "-webkit-transform-origin" {
                    if !node_has_important_css_prop(node, "transform-origin", css)
                        && !node_has_important_css_prop(node, "-webkit-transform-origin", css)
                    {
                        css_origin = Some(value);
                    }
                } else if prop != "transform"
                    && prop != "transform-box"
                    && !node_has_important_css_prop(node, &prop, css)
                {
                    let sanitized = sanitize_svg_attr_value(&prop, value);
                    anim_base_overrides.insert(prop.clone(), sanitized.clone());
                    child_overrides.insert(prop.clone(), sanitized);
                }
            }
        }
    }

    // Per SVG2, `display: none` elements do not contribute to an ancestor container's bounding box.
    let eff_display = child_overrides
        .get("display")
        .cloned()
        .or_else(|| resolve_local_static_prop_value(node, "display", css, true));
    if eff_display.is_some_and(|d| d.trim().eq_ignore_ascii_case("none")) {
        return None;
    }

    let next_stroke = resolve_node_inherited_stroke(node, css, &child_overrides, inherited_stroke);
    let child_ref_overrides = build_ref_box_overrides(&child_overrides, &next_stroke);

    let tf_blocked = node_has_important_css_prop(node, "transform", css)
        || node_has_important_css_prop(node, "-webkit-transform", css);
    let (mut replaced_tf, mut transform_extra) = if tf_blocked {
        (None, Vec::new())
    } else {
        resolve_smil_transforms(&mut smil_transform_contribs, node.attribute("transform"))
    };
    let (motion_rep, motion_extra) = resolve_smil_transforms(&mut smil_motion_contribs, None);
    if let Some(m) = motion_rep {
        transform_extra.push(m);
    }
    transform_extra.extend(motion_extra);
    let mut css_tf: Option<String> = None;
    let compute_child_own_ref_box =
        |visited: &mut HashSet<NodeId>,
         cache: &mut HashMap<RefBoxCacheKey, (f32, f32, f32, f32)>|
         -> (f32, f32, f32, f32) {
            match css_tbox {
                CssTransformBox::ViewBox => (view_box[0], view_box[1], view_box[2], view_box[3]),
                CssTransformBox::FillBox | CssTransformBox::StrokeBox => {
                    let inc_stroke = matches!(css_tbox, CssTransformBox::StrokeBox);
                    let cache_key = RefBoxCacheKey {
                        node: node.id(),
                        include_stroke: inc_stroke,
                        view_box: [
                            view_box[0].to_bits(),
                            view_box[1].to_bits(),
                            view_box[2].to_bits(),
                            view_box[3].to_bits(),
                        ],
                        stroke: inc_stroke.then(|| next_stroke.clone()),
                        use_vp: use_vp_override.map(|(w, h)| (w.map(f32::to_bits), h.map(f32::to_bits))),
                    };
                    if let Some(&cached) = cache.get(&cache_key) {
                        return cached;
                    }
                    let computed = eval_node_bbox_for_ref_box(
                        node,
                        css,
                        view_box,
                        identity,
                        inc_stroke,
                        false,
                        Some(&child_ref_overrides),
                        &next_stroke,
                        anim_ctx,
                        visited,
                        use_vp_override,
                        cache,
                        depth + 1,
                    )
                    .map_or(
                        (view_box[0], view_box[1], view_box[2], view_box[3]),
                        |b| (b.min_x, b.min_y, b.max_x - b.min_x, b.max_y - b.min_y),
                    );
                    cache.insert(cache_key, computed);
                    computed
                }
            }
        };
    let mut cached_own_rb: Option<(f32, f32, f32, f32)> = None;
    if let Some(ctx) = anim_ctx
        && !tf_blocked
        && !css_anims.is_empty()
    {
        let own_rb = *cached_own_rb
            .get_or_insert_with(|| compute_child_own_ref_box(use_visited, own_rb_cache));
        let mut stacked_tf_overrides: Option<HashMap<String, String>> =
            replaced_tf.as_ref().map(|smil_tf| {
                let mut m = child_ref_overrides.clone();
                m.insert("transform".to_owned(), smil_tf.clone());
                m
            });
        for anim in &css_anims {
            let Some(frames) = css.keyframes.get(&anim.name) else {
                continue;
            };
            let ov_ref = stacked_tf_overrides.as_ref().unwrap_or(&child_ref_overrides);
            let evaluated = evaluate_css_animation_pass(
                anim,
                frames,
                ctx.time,
                node,
                css,
                css_tbox,
                view_box,
                ov_ref,
                Some(own_rb),
                true,
            );
            if let Some(val) = evaluated.get("transform") {
                css_tf = Some(val.clone());
                if css_anims.len() > 1 {
                    stacked_tf_overrides
                        .get_or_insert_with(|| child_ref_overrides.clone())
                        .insert("transform".to_owned(), val.clone());
                }
            }
        }
    }
    if let Some(ct) = css_tf {
        if is_css_none_transform_keyword(ct.trim()) {
            replaced_tf = Some(String::new());
        } else {
            let own_rb = *cached_own_rb
                .get_or_insert_with(|| compute_child_own_ref_box(use_visited, own_rb_cache));
            if let Some(svg_t) = css_transform_to_svg(
                &ct,
                css_origin.as_deref(),
                css_tbox,
                node,
                css,
                view_box,
                &child_ref_overrides,
                Some(own_rb),
            ) {
                replaced_tf = Some(svg_t);
            }
        }
    } else if replaced_tf.is_none()
        && let Some(static_css_tf) = resolve_local_static_prop_value(node, "transform", css, false)
            .or_else(|| resolve_local_static_prop_value(node, "-webkit-transform", css, false))
    {
        if is_css_none_transform_keyword(static_css_tf.trim()) {
            replaced_tf = Some(String::new());
        } else {
            let own_rb = *cached_own_rb
                .get_or_insert_with(|| compute_child_own_ref_box(use_visited, own_rb_cache));
            if let Some(svg_t) = css_transform_to_svg(
                &static_css_tf,
                css_origin.as_deref(),
                css_tbox,
                node,
                css,
                view_box,
                &child_ref_overrides,
                Some(own_rb),
            ) {
                replaced_tf = Some(svg_t);
            }
        }
    } else if replaced_tf.is_none()
        && css_origin.is_some()
        && let Some(xml_tf) = node.attribute("transform")
        && !xml_tf.trim().is_empty()
    {
        let own_rb = *cached_own_rb
            .get_or_insert_with(|| compute_child_own_ref_box(use_visited, own_rb_cache));
        if let Some(svg_t) = css_transform_to_svg(
            xml_tf,
            css_origin.as_deref(),
            css_tbox,
            node,
            css,
            view_box,
            &child_ref_overrides,
            Some(own_rb),
        ) {
            replaced_tf = Some(svg_t);
        }
    }

    let base_tf = node.attribute("transform").map(str::to_owned);
    let final_tf = compose_transforms(base_tf, replaced_tf, &transform_extra);
    let next_mat = if let Some(ref tf_str) = final_tf {
        mat_mul(acc_mat, parse_svg_transform_matrix(tf_str))
    } else {
        acc_mat
    };
    eval_node_bbox_for_ref_box(
        node,
        css,
        view_box,
        next_mat,
        include_stroke,
        false,
        Some(&child_ref_overrides),
        &next_stroke,
        anim_ctx,
        use_visited,
        use_vp_override,
        own_rb_cache,
        depth,
    )
}

fn resolve_transform_reference_box_with_ctx<'a, 'input>(
    transform_box: CssTransformBox,
    node: Node<'a, 'input>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
    anim_ctx: Option<AnimRefBoxCtx<'a, 'input>>,
) -> (f32, f32, f32, f32) {
    match transform_box {
        CssTransformBox::ViewBox => (view_box[0], view_box[1], view_box[2], view_box[3]),
        CssTransformBox::FillBox | CssTransformBox::StrokeBox => {
            let include_stroke = matches!(transform_box, CssTransformBox::StrokeBox);
            let default_stroke;
            let stroke = if let Some(ctx) = anim_ctx {
                ctx.inherited_stroke
            } else {
                default_stroke = InheritedStroke {
                    stroke: overrides
                        .get("stroke")
                        .cloned()
                        .or_else(|| resolve_static_prop_value(node, "stroke", css)),
                    stroke_width: overrides
                        .get("stroke-width")
                        .cloned()
                        .or_else(|| resolve_static_prop_value(node, "stroke-width", css)),
                    stroke_linecap: overrides
                        .get("stroke-linecap")
                        .cloned()
                        .or_else(|| resolve_static_prop_value(node, "stroke-linecap", css)),
                    stroke_linejoin: overrides
                        .get("stroke-linejoin")
                        .cloned()
                        .or_else(|| resolve_static_prop_value(node, "stroke-linejoin", css)),
                    stroke_miterlimit: overrides
                        .get("stroke-miterlimit")
                        .cloned()
                        .or_else(|| resolve_static_prop_value(node, "stroke-miterlimit", css)),
                };
                &default_stroke
            };
            let mut use_visited = HashSet::new();
            let mut own_rb_cache = HashMap::new();
            if let Some(b) = eval_node_bbox_for_ref_box(
                node,
                css,
                view_box,
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                include_stroke,
                false,
                Some(overrides),
                stroke,
                anim_ctx,
                &mut use_visited,
                None,
                &mut own_rb_cache,
                0,
            ) {
                (b.min_x, b.min_y, b.max_x - b.min_x, b.max_y - b.min_y)
            } else {
                (view_box[0], view_box[1], view_box[2], view_box[3])
            }
        }
    }
}

fn resolve_transform_reference_box(
    transform_box: CssTransformBox,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
) -> (f32, f32, f32, f32) {
    resolve_transform_reference_box_with_ctx(transform_box, node, css, view_box, overrides, None)
}

#[allow(clippy::too_many_arguments)]
fn css_transform_to_svg(
    css_transform: &str,
    origin: Option<&str>,
    transform_box: CssTransformBox,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
    override_ref_box: Option<(f32, f32, f32, f32)>,
) -> Option<String> {
    let trimmed = css_transform.trim();
    if trimmed.is_empty() || is_css_none_transform_keyword(trimmed) {
        return None;
    }
    let funcs = parse_css_transform_functions(trimmed);
    if funcs.is_empty() {
        return None;
    }

    let ref_box = override_ref_box.unwrap_or_else(|| {
        resolve_transform_reference_box(transform_box, node, css, view_box, overrides)
    });
    let (_, _, ref_w, ref_h) = ref_box;
    let resolve_x = |a: TransformArg| {
        if a.is_percent {
            a.value / 100.0 * ref_w
        } else {
            a.value
        }
    };
    let resolve_y = |a: TransformArg| {
        if a.is_percent {
            a.value / 100.0 * ref_h
        } else {
            a.value
        }
    };

    let mut ops: Vec<String> = Vec::new();
    for (name, args) in funcs {
        match name.as_str() {
            "rotate" | "rotatez" => {
                if args.len() >= 3 {
                    ops.push(format!(
                        "rotate({} {} {})",
                        fmt_num(args[0].value),
                        fmt_num(args[1].value),
                        fmt_num(args[2].value),
                    ));
                } else if let Some(deg) = args.first() {
                    ops.push(format!("rotate({})", fmt_num(deg.value)));
                }
            }
            "scale" | "scale3d" => {
                if args.len() == 1 {
                    ops.push(format!("scale({})", fmt_scale_num(args[0].value)));
                } else if args.len() >= 2 {
                    if (args[0].value - args[1].value).abs()
                        <= 1e-6 * args[0].value.abs().max(args[1].value.abs())
                    {
                        ops.push(format!("scale({})", fmt_scale_num(args[0].value)));
                    } else {
                        ops.push(format!(
                            "scale({} {})",
                            fmt_scale_num(args[0].value),
                            fmt_scale_num(args[1].value)
                        ));
                    }
                }
            }
            "scalex" => {
                if let Some(sx) = args.first() {
                    ops.push(format!("scale({} 1)", fmt_scale_num(sx.value)));
                }
            }
            "scaley" => {
                if let Some(sy) = args.first() {
                    ops.push(format!("scale(1 {})", fmt_scale_num(sy.value)));
                }
            }
            "translate" | "translate3d" => {
                let x = args.first().copied().map_or(0.0, resolve_x);
                let y = args.get(1).copied().map_or(0.0, resolve_y);
                ops.push(format!("translate({} {})", fmt_num(x), fmt_num(y)));
            }
            "translatex" => {
                if let Some(&x) = args.first() {
                    ops.push(format!("translate({} 0)", fmt_num(resolve_x(x))));
                }
            }
            "translatey" => {
                if let Some(&y) = args.first() {
                    ops.push(format!("translate(0 {})", fmt_num(resolve_y(y))));
                }
            }
            "skew" => {
                if let Some(ax) = args.first() {
                    if let Some(ay) = args.get(1) {
                        let tx = ax.value.to_radians().d_tan();
                        let ty = ay.value.to_radians().d_tan();
                        if tx.is_finite() && ty.is_finite() {
                            ops.push(format!("matrix(1 {} {} 1 0 0)", fmt_num(ty), fmt_num(tx)));
                        }
                    } else {
                        ops.push(format!("skewX({})", fmt_num(ax.value)));
                    }
                }
            }
            "skewx" => {
                if let Some(a) = args.first() {
                    ops.push(format!("skewX({})", fmt_num(a.value)));
                }
            }
            "skewy" => {
                if let Some(a) = args.first() {
                    ops.push(format!("skewY({})", fmt_num(a.value)));
                }
            }
            "matrix"
                if args.len() >= 6 => {
                    ops.push(format!(
                        "matrix({} {} {} {} {} {})",
                        fmt_matrix_num(args[0].value),
                        fmt_matrix_num(args[1].value),
                        fmt_matrix_num(args[2].value),
                        fmt_matrix_num(args[3].value),
                        fmt_matrix_num(args[4].value),
                        fmt_matrix_num(args[5].value),
                    ));
                }
            _ => {}
        }
    }
    if ops.is_empty() {
        return None;
    }

    let (ox, oy) = resolve_transform_origin(
        origin,
        transform_box,
        node,
        css,
        view_box,
        overrides,
        Some(ref_box),
    );
    let inner = ops.join(" ");
    if ox.abs() > 1e-4 || oy.abs() > 1e-4 {
        Some(format!(
            "translate({} {}) {} translate({} {})",
            fmt_num(ox),
            fmt_num(oy),
            inner,
            fmt_num(-ox),
            fmt_num(-oy),
        ))
    } else {
        Some(inner)
    }
}

/// Strips CSS `px` suffixes from SVG geometry attributes (`cx`, `cy`, `r`, `x`, `y`, `width`, `height`, etc.)
/// so SVG 1.1 parsers and `resvg` always honor the animated user-space coordinates.
fn sanitize_svg_attr_value(prop: &str, value: String) -> String {
    if matches!(
        prop,
        "x" | "y" | "cx" | "cy" | "r" | "rx" | "ry" | "width" | "height" | "x1" | "y1" | "x2" | "y2"
    )
        && let Some((num, unit)) = parse_num_with_unit(&value)
            && (unit.is_empty() || unit.eq_ignore_ascii_case("px")) {
                return fmt_num(num);
            }
    value
}

#[allow(clippy::too_many_arguments)]
fn resolve_transform_origin(
    origin: Option<&str>,
    transform_box: CssTransformBox,
    node: Node<'_, '_>,
    css: &CssStyleInfo,
    view_box: [f32; 4],
    overrides: &HashMap<String, String>,
    override_ref_box: Option<(f32, f32, f32, f32)>,
) -> (f32, f32) {
    let (ref_x, ref_y, ref_w, ref_h) = override_ref_box.unwrap_or_else(|| {
        resolve_transform_reference_box(transform_box, node, css, view_box, overrides)
    });
    let Some(raw) = origin else {
        return if matches!(transform_box, CssTransformBox::ViewBox) {
            (0.0, 0.0)
        } else {
            (ref_x, ref_y)
        };
    };
    let parts = split_css_ws_tokens(raw);
    if parts.is_empty() {
        return if matches!(transform_box, CssTransformBox::ViewBox) {
            (0.0, 0.0)
        } else {
            (ref_x, ref_y)
        };
    }

    let cx = ref_x + ref_w * 0.5;
    let cy = ref_y + ref_h * 0.5;
    let parse_axis = |tok: &str, min: f32, span: f32, center: f32| -> f32 {
        match tok.to_ascii_lowercase().as_str() {
            "center" => center,
            "left" | "top" => min,
            "right" | "bottom" => min + span,
            s if s.ends_with('%') => {
                let pct = s[..s.len() - 1].parse::<f32>().unwrap_or(50.0) / 100.0;
                min + span * pct
            }
            s => {
                if let Some((val, used_pct)) = crate::css::eval_css_calc_px(s, Some(span)) {
                    if used_pct || !matches!(transform_box, CssTransformBox::ViewBox) {
                        min + val
                    } else {
                        val
                    }
                } else {
                    match parse_css_abs_length_px(s) {
                        Some(val) if !matches!(transform_box, CssTransformBox::ViewBox) => {
                            min + val
                        }
                        Some(val) => val,
                        None => center,
                    }
                }
            }
        }
    };

    let (x_tok, y_tok) = if parts.len() == 1 {
        let p0 = parts[0].to_ascii_lowercase();
        if p0 == "top" || p0 == "bottom" {
            ("center", parts[0])
        } else if p0 == "left" || p0 == "right" {
            (parts[0], "center")
        } else {
            (parts[0], "center")
        }
    } else {
        let p0 = parts[0].to_ascii_lowercase();
        let p1 = parts[1].to_ascii_lowercase();
        if p0 == "top" || p0 == "bottom" || p1 == "left" || p1 == "right" {
            (parts[1], parts[0])
        } else {
            (parts[0], parts[1])
        }
    };

    (
        parse_axis(x_tok, ref_x, ref_w, cx),
        parse_axis(y_tok, ref_y, ref_h, cy),
    )
}

#[derive(Clone, Copy, Debug)]
struct BBox {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl BBox {
    fn empty() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    fn is_valid(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.max_x >= self.min_x
            && self.max_y >= self.min_y
    }

    fn include_point(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if x < self.min_x {
            self.min_x = x;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if y > self.max_y {
            self.max_y = y;
        }
    }

    fn merge(&mut self, other: BBox) {
        if !other.is_valid() {
            return;
        }
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    fn intersect(self, other: BBox) -> Option<Self> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        let res = Self {
            min_x: self.min_x.max(other.min_x),
            min_y: self.min_y.max(other.min_y),
            max_x: self.max_x.min(other.max_x),
            max_y: self.max_y.min(other.max_y),
        };
        res.is_valid().then_some(res)
    }

    fn transform(self, m: [f32; 6]) -> Self {
        if !self.is_valid() {
            return self;
        }
        let mut out = Self::empty();
        for x in [self.min_x, self.max_x] {
            for y in [self.min_y, self.max_y] {
                out.include_point(m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
            }
        }
        out
    }
}

fn mat_mul(m1: [f32; 6], m2: [f32; 6]) -> [f32; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

#[inline]
fn mat_point(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[inline]
fn mat_vec(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y, m[1] * x + m[3] * y)
}

fn parse_svg_transform_matrix(raw: &str) -> [f32; 6] {
    let mut mat = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = raw;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',');
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            break;
        };
        let args = parse_number_list(&after[..close]);
        let fn_name = name
            .split(|c: char| c.is_whitespace() || c == ',')
            .next_back()
            .unwrap_or("")
            .to_ascii_lowercase();
        let next = match fn_name.as_str() {
            "translate" | "translate3d" if !args.is_empty() => {
                Some([1.0, 0.0, 0.0, 1.0, args[0], args.get(1).copied().unwrap_or(0.0)])
            }
            "scale" | "scale3d" if !args.is_empty() => Some([
                args[0],
                0.0,
                0.0,
                args.get(1).copied().unwrap_or(args[0]),
                0.0,
                0.0,
            ]),
            "rotate" | "rotatez" if !args.is_empty() => {
                let rad = args[0].to_radians();
                let (s, c) = rad.d_sin_cos();
                if args.len() >= 3 {
                    let (cx, cy) = (args[1], args[2]);
                    Some(mat_mul(
                        [1.0, 0.0, 0.0, 1.0, cx, cy],
                        mat_mul([c, s, -s, c, 0.0, 0.0], [1.0, 0.0, 0.0, 1.0, -cx, -cy]),
                    ))
                } else {
                    Some([c, s, -s, c, 0.0, 0.0])
                }
            }
            "skew" if !args.is_empty() => {
                let tx = args[0].to_radians().d_tan();
                let ty = args.get(1).copied().unwrap_or(0.0).to_radians().d_tan();
                Some([1.0, ty, tx, 1.0, 0.0, 0.0])
            }
            "skewx" if !args.is_empty() => Some([1.0, 0.0, args[0].to_radians().d_tan(), 1.0, 0.0, 0.0]),
            "skewy" if !args.is_empty() => Some([1.0, args[0].to_radians().d_tan(), 0.0, 1.0, 0.0, 0.0]),
            "matrix" if args.len() >= 6 => {
                Some([args[0], args[1], args[2], args[3], args[4], args[5]])
            }
            "matrix3d" if args.len() == 16 => {
                let planar = args[2].abs() <= 1e-6
                    && args[3].abs() <= 1e-6
                    && args[6].abs() <= 1e-6
                    && args[7].abs() <= 1e-6
                    && args[8].abs() <= 1e-6
                    && args[9].abs() <= 1e-6
                    && (args[10] - 1.0).abs() <= 1e-6
                    && args[11].abs() <= 1e-6
                    && args[14].abs() <= 1e-6
                    && (args[15] - 1.0).abs() <= 1e-6;
                planar.then_some([args[0], args[1], args[4], args[5], args[12], args[13]])
            }
            _ => None,
        };
        if let Some(m) = next {
            mat = mat_mul(mat, m);
        }
        rest = &after[close + 1..];
    }
    mat
}

fn include_cubic_1d(p0: f32, p1: f32, p2: f32, p3: f32, mut record: impl FnMut(f32)) {
    record(p0);
    record(p3);
    let (p0d, p1d, p2d, p3d) = (f64::from(p0), f64::from(p1), f64::from(p2), f64::from(p3));
    let a = -p0d + 3.0 * p1d - 3.0 * p2d + p3d;
    let b = 2.0 * (p0d - 2.0 * p1d + p2d);
    let c = p1d - p0d;
    let mut eval = |t: f64| {
        if t > 0.0 && t < 1.0 {
            let mt = 1.0 - t;
            let val = mt * mt * mt * p0d
                + 3.0 * mt * mt * t * p1d
                + 3.0 * mt * t * t * p2d
                + t * t * t * p3d;
            record(val as f32);
        }
    };
    let scale = a.abs().max(b.abs()).max(c.abs());
    if a.abs() <= 1e-12 * scale.max(1.0) {
        if b.abs() > 1e-12 * scale.max(1.0) {
            eval(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let s = disc.sqrt();
            // Numerically stable Citardauq quadratic formula avoids catastrophic cancellation
            // when `a` is tiny compared to `b` (near-quadratic cubics like `0.1, 100, 100, 0.1`).
            let q = -0.5 * (b + if b >= 0.0 { s } else { -s });
            if q.abs() > 1e-15 {
                eval(q / a);
                eval(c / q);
            } else {
                eval((-b + s) / (2.0 * a));
                eval((-b - s) / (2.0 * a));
            }
        }
    }
}

fn include_quad_1d(p0: f32, p1: f32, p2: f32, mut record: impl FnMut(f32)) {
    record(p0);
    record(p2);
    let denom = p0 - 2.0 * p1 + p2;
    if denom.abs() > 1e-6 {
        let t = (p0 - p1) / denom;
        if t > 0.0 && t < 1.0 {
            let mt = 1.0 - t;
            record(mt * mt * p0 + 2.0 * mt * t * p1 + t * t * p2);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn include_arc_bbox(
    b: &mut BBox,
    mat: [f32; 6],
    x1: f32,
    y1: f32,
    rx_in: f32,
    ry_in: f32,
    phi_deg: f32,
    large_arc: bool,
    sweep: bool,
    x2: f32,
    y2: f32,
) {
    let (wx1, wy1) = mat_point(mat, x1, y1);
    let (wx2, wy2) = mat_point(mat, x2, y2);
    b.include_point(wx1, wy1);
    b.include_point(wx2, wy2);
    let mut rx = f64::from(rx_in).abs();
    let mut ry = f64::from(ry_in).abs();
    let dx2 = (f64::from(x1) - f64::from(x2)) * 0.5;
    let dy2 = (f64::from(y1) - f64::from(y2)) * 0.5;
    if rx <= 1e-12 || ry <= 1e-12 || (dx2.abs() <= 1e-12 && dy2.abs() <= 1e-12) {
        return;
    }
    let phi = f64::from(phi_deg).to_radians();
    let (sin_phi, cos_phi) = phi.d_sin_cos();
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = rx2 * y1p2 + ry2 * x1p2;
    if den <= 1e-30 {
        return;
    }
    let coef = if large_arc == sweep { -1.0 } else { 1.0 } * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-(ry * x1p / rx));
    let cx = (cos_phi * cxp - sin_phi * cyp + (f64::from(x1) + f64::from(x2)) * 0.5) as f32;
    let cy = (sin_phi * cxp + cos_phi * cyp + (f64::from(y1) + f64::from(y2)) * 0.5) as f32;
    let angle_between = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let len = ux.d_hypot(uy) * vx.d_hypot(vy);
        if len < 1e-12 {
            return 0.0;
        }
        let cross = ux * vy - uy * vx;
        let dot = ux * vx + uy * vy;
        cross.d_atan2(dot)
    };
    let theta1 = angle_between(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dtheta = angle_between(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    }
    if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }
    let rx = rx as f32;
    let ry = ry as f32;
    let sin_phi = sin_phi as f32;
    let cos_phi = cos_phi as f32;
    let t_min = theta1.min(theta1 + dtheta) as f32;
    let t_max = theta1.max(theta1 + dtheta) as f32;
    // Transformed arc: P(t) = c' + u*cos(t) + v*sin(t)
    let (wcx, wcy) = mat_point(mat, cx, cy);
    let (ux, uy) = mat_vec(mat, cos_phi * rx, sin_phi * rx);
    let (vx, vy) = mat_vec(mat, -sin_phi * ry, cos_phi * ry);
    let candidates = [vx.d_atan2(ux), vy.d_atan2(uy)];
    for base in candidates {
        for k in -4..=4 {
            let t = base + (k as f32) * std::f32::consts::PI;
            if t >= t_min && t <= t_max {
                let (st, ct) = t.d_sin_cos();
                b.include_point(wcx + ux * ct + vx * st, wcy + uy * ct + vy * st);
            }
        }
    }
}

fn path_bbox(d: &str, mat: [f32; 6]) -> Option<BBox> {
    let tokens = tokenize_path_d(d);
    if tokens.is_empty() {
        return None;
    }
    let mut b = BBox::empty();
    let mut i = 0;
    let mut cmd = '\0';
    let mut cx = 0.0_f32;
    let mut cy = 0.0_f32;
    let mut sx = 0.0_f32;
    let mut sy = 0.0_f32;
    let mut last_cpx = 0.0_f32;
    let mut last_cpy = 0.0_f32;
    let mut last_cmd = '\0';

    let next_num = |idx: &mut usize| -> Option<f32> {
        match tokens.get(*idx) {
            Some(PathTok::Num(v)) => {
                *idx += 1;
                Some(*v)
            }
            _ => None,
        }
    };

    while i < tokens.len() {
        if let PathTok::Cmd(c) = tokens[i] {
            cmd = c;
            i += 1;
        } else if cmd == '\0' {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let u = cmd.to_ascii_uppercase();
        if u == 'Z' {
            let (wx, wy) = mat_point(mat, cx, cy);
            b.include_point(wx, wy);
            cx = sx;
            cy = sy;
            last_cmd = cmd;
            cmd = '\0';
            continue;
        }
        match u {
            'M' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                sx = cx;
                sy = cy;
                last_cmd = cmd;
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else {
                    break;
                };
                let nx = if rel { cx + x } else { x };
                let ny = if rel { cy + y } else { y };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, nx, ny);
                b.include_point(wx0, wy0);
                b.include_point(wx1, wy1);
                cx = nx;
                cy = ny;
                last_cmd = cmd;
            }
            'H' => {
                let Some(x) = next_num(&mut i) else { break };
                let nx = if rel { cx + x } else { x };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, nx, cy);
                b.include_point(wx0, wy0);
                b.include_point(wx1, wy1);
                cx = nx;
                last_cmd = cmd;
            }
            'V' => {
                let Some(y) = next_num(&mut i) else { break };
                let ny = if rel { cy + y } else { y };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, cx, ny);
                b.include_point(wx0, wy0);
                b.include_point(wx1, wy1);
                cy = ny;
                last_cmd = cmd;
            }
            'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                ) else {
                    break;
                };
                let (ax1, ay1) = if rel { (cx + x1, cy + y1) } else { (x1, y1) };
                let (ax2, ay2) = if rel { (cx + x2, cy + y2) } else { (x2, y2) };
                let (ax, ay) = if rel { (cx + x, cy + y) } else { (x, y) };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, ax1, ay1);
                let (wx2, wy2) = mat_point(mat, ax2, ay2);
                let (wx3, wy3) = mat_point(mat, ax, ay);
                include_cubic_1d(wx0, wx1, wx2, wx3, |vx| b.include_point(vx, wy0));
                include_cubic_1d(wy0, wy1, wy2, wy3, |vy| b.include_point(wx0, vy));
                b.include_point(wx3, wy3);
                last_cpx = ax2;
                last_cpy = ay2;
                cx = ax;
                cy = ay;
                last_cmd = cmd;
            }
            'S' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                ) else {
                    break;
                };
                let (ax1, ay1) = if matches!(last_cmd, 'C' | 'c' | 'S' | 's') {
                    (2.0 * cx - last_cpx, 2.0 * cy - last_cpy)
                } else {
                    (cx, cy)
                };
                let (ax2, ay2) = if rel { (cx + x2, cy + y2) } else { (x2, y2) };
                let (ax, ay) = if rel { (cx + x, cy + y) } else { (x, y) };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, ax1, ay1);
                let (wx2, wy2) = mat_point(mat, ax2, ay2);
                let (wx3, wy3) = mat_point(mat, ax, ay);
                include_cubic_1d(wx0, wx1, wx2, wx3, |vx| b.include_point(vx, wy0));
                include_cubic_1d(wy0, wy1, wy2, wy3, |vy| b.include_point(wx0, vy));
                b.include_point(wx3, wy3);
                last_cpx = ax2;
                last_cpy = ay2;
                cx = ax;
                cy = ay;
                last_cmd = cmd;
            }
            'Q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                ) else {
                    break;
                };
                let (ax1, ay1) = if rel { (cx + x1, cy + y1) } else { (x1, y1) };
                let (ax, ay) = if rel { (cx + x, cy + y) } else { (x, y) };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, ax1, ay1);
                let (wx2, wy2) = mat_point(mat, ax, ay);
                include_quad_1d(wx0, wx1, wx2, |vx| b.include_point(vx, wy0));
                include_quad_1d(wy0, wy1, wy2, |vy| b.include_point(wx0, vy));
                b.include_point(wx2, wy2);
                last_cpx = ax1;
                last_cpy = ay1;
                cx = ax;
                cy = ay;
                last_cmd = cmd;
            }
            'T' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else {
                    break;
                };
                let (ax1, ay1) = if matches!(last_cmd, 'Q' | 'q' | 'T' | 't') {
                    (2.0 * cx - last_cpx, 2.0 * cy - last_cpy)
                } else {
                    (cx, cy)
                };
                let (ax, ay) = if rel { (cx + x, cy + y) } else { (x, y) };
                let (wx0, wy0) = mat_point(mat, cx, cy);
                let (wx1, wy1) = mat_point(mat, ax1, ay1);
                let (wx2, wy2) = mat_point(mat, ax, ay);
                include_quad_1d(wx0, wx1, wx2, |vx| b.include_point(vx, wy0));
                include_quad_1d(wy0, wy1, wy2, |vy| b.include_point(wx0, vy));
                b.include_point(wx2, wy2);
                last_cpx = ax1;
                last_cpy = ay1;
                cx = ax;
                cy = ay;
                last_cmd = cmd;
            }
            'A' => {
                let (Some(rx), Some(ry), Some(rot), Some(large), Some(sweep), Some(x), Some(y)) = (
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                    next_num(&mut i),
                ) else {
                    break;
                };
                let (ax, ay) = if rel { (cx + x, cy + y) } else { (x, y) };
                include_arc_bbox(
                    &mut b,
                    mat,
                    cx,
                    cy,
                    rx,
                    ry,
                    rot,
                    large >= 0.5,
                    sweep >= 0.5,
                    ax,
                    ay,
                );
                cx = ax;
                cy = ay;
                last_cmd = cmd;
            }
            _ => break,
        }
    }
    b.is_valid().then_some(b)
}

fn parse_geom_len(raw: &str, ref_span: f32) -> Option<f32> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f32>().ok()?;
        return (v.is_finite() && ref_span.is_finite()).then_some(ref_span * (v / 100.0));
    }
    parse_css_abs_length_px(s)
}

fn shape_world_bbox(node: Node<'_, '_>, mat: [f32; 6], view_box: [f32; 4]) -> Option<BBox> {
    shape_world_bbox_with_overrides(node, mat, view_box, None)
}

fn shape_world_bbox_with_overrides(
    node: Node<'_, '_>,
    mat: [f32; 6],
    view_box: [f32; 4],
    overrides: Option<&HashMap<String, String>>,
) -> Option<BBox> {
    let attr = |name: &str| {
        overrides
            .and_then(|ov| ov.get(name).map(String::as_str))
            .or_else(|| node.attribute(name))
    };
    let vw = view_box[2];
    let vh = view_box[3];
    let vdiag = vw.d_hypot(vh) / std::f32::consts::SQRT_2;
    match node.tag_name().name() {
        "path" => attr("d").and_then(|d| path_bbox(d, mat)),
        "circle" => {
            let cx = attr("cx")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0);
            let cy = attr("cy")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0);
            let r = attr("r")
                .and_then(|s| parse_geom_len(s, vdiag))
                .unwrap_or(0.0)
                .abs();
            let (tx, ty) = mat_point(mat, cx, cy);
            let hx = (mat[0] * r).d_hypot(mat[2] * r);
            let hy = (mat[1] * r).d_hypot(mat[3] * r);
            Some(BBox {
                min_x: tx - hx,
                min_y: ty - hy,
                max_x: tx + hx,
                max_y: ty + hy,
            })
        }
        "ellipse" => {
            let cx = attr("cx")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0);
            let cy = attr("cy")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0);
            let rx = attr("rx")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0)
                .abs();
            let ry = attr("ry")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0)
                .abs();
            let (tx, ty) = mat_point(mat, cx, cy);
            let hx = (mat[0] * rx).d_hypot(mat[2] * ry);
            let hy = (mat[1] * rx).d_hypot(mat[3] * ry);
            Some(BBox {
                min_x: tx - hx,
                min_y: ty - hy,
                max_x: tx + hx,
                max_y: ty + hy,
            })
        }
        "rect" => {
            let x = attr("x")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0);
            let y = attr("y")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0);
            let w = attr("width")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0)
                .abs();
            let h = attr("height")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0)
                .abs();
            let mut b = BBox::empty();
            for px in [x, x + w] {
                for py in [y, y + h] {
                    let (wx, wy) = mat_point(mat, px, py);
                    b.include_point(wx, wy);
                }
            }
            b.is_valid().then_some(b)
        }
        "line" => {
            let x1 = attr("x1")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0);
            let y1 = attr("y1")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0);
            let x2 = attr("x2")
                .and_then(|s| parse_geom_len(s, vw))
                .unwrap_or(0.0);
            let y2 = attr("y2")
                .and_then(|s| parse_geom_len(s, vh))
                .unwrap_or(0.0);
            let (wx1, wy1) = mat_point(mat, x1, y1);
            let (wx2, wy2) = mat_point(mat, x2, y2);
            let mut b = BBox::empty();
            b.include_point(wx1, wy1);
            b.include_point(wx2, wy2);
            b.is_valid().then_some(b)
        }
        "polyline" | "polygon" => {
            let mut b = BBox::empty();
            if let Some(pts_raw) = attr("points") {
                for (px, py) in svgtypes::PointsParser::from(pts_raw) {
                    let (wx, wy) = mat_point(mat, px as f32, py as f32);
                    b.include_point(wx, wy);
                }
            }
            b.is_valid().then_some(b)
        }
        _ => None,
    }
}

fn node_local_bbox(node: Node<'_, '_>, apply_own_transform: bool, view_box: [f32; 4]) -> Option<BBox> {
    let tag = node.tag_name().name();
    if matches!(
        tag,
        "defs" | "clipPath" | "mask" | "title" | "desc" | "style" | "pattern" | "filter" | "symbol"
    ) || ANIMATION_TAGS.contains(&tag)
    {
        return None;
    }
    let own_mat = if apply_own_transform {
        node.attribute("transform")
            .map(parse_svg_transform_matrix)
            .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
    } else {
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
    };
    if let Some(b) = shape_world_bbox(node, own_mat, view_box) {
        return Some(b);
    }
    let mut union = BBox::empty();
    for child in node.children().filter(|c| c.is_element()) {
        if let Some(cb) = node_local_bbox(child, true, view_box) {
            union.merge(if apply_own_transform && node.attribute("transform").is_some() {
                cb.transform(own_mat)
            } else {
                cb
            });
        }
    }
    union.is_valid().then_some(union)
}

#[derive(Clone, Copy)]
struct VisualInherit {
    mat: [f32; 6],
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    has_fill: bool,
    has_stroke: bool,
    stroke_width: f32,
    clip: Option<BBox>,
    hidden: bool,
}

#[derive(Clone, Copy)]
struct ClipDef {
    bbox: BBox,
    object_bounding_box: bool,
}

fn collect_clip_paths(doc: &Document<'_>, view_box: [f32; 4]) -> HashMap<String, ClipDef> {
    let mut out = HashMap::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() != "clipPath" {
            continue;
        }
        let Some(id) = node.attribute("id") else {
            continue;
        };
        let object_bounding_box = node
            .attribute("clipPathUnits")
            .is_some_and(|v| v.trim() == "objectBoundingBox");
        let clip_vb = if object_bounding_box {
            [0.0, 0.0, 1.0, 1.0]
        } else {
            view_box
        };
        let mut union = BBox::empty();
        for child in node.children().filter(|c| c.is_element()) {
            if let Some(cb) = node_local_bbox(child, true, clip_vb) {
                union.merge(cb);
            }
        }
        if union.is_valid() {
            if let Some(tf) = node.attribute("transform") {
                union = union.transform(parse_svg_transform_matrix(tf));
            }
            out.insert(
                id.to_owned(),
                ClipDef {
                    bbox: union,
                    object_bounding_box,
                },
            );
        }
    }
    out
}

fn has_percent_geometry(doc: &Document<'_>) -> bool {
    const GEOM_ATTRS: &[&str] = &[
        "x", "y", "cx", "cy", "r", "rx", "ry", "width", "height", "x1", "y1", "x2", "y2",
    ];
    for node in doc.descendants().filter(|n| n.is_element()) {
        if !matches!(node.tag_name().name(), "rect" | "circle" | "ellipse" | "line") {
            continue;
        }
        if node
            .ancestors()
            .any(|a| a.is_element() && matches!(a.tag_name().name(), "defs" | "clipPath" | "mask" | "pattern"))
        {
            continue;
        }
        for attr in GEOM_ATTRS {
            if node
                .attribute(*attr)
                .is_some_and(|v| v.trim().ends_with('%'))
            {
                return true;
            }
        }
    }
    false
}

fn has_percent_viewport_dependent_attr(doc: &Document<'_>) -> bool {
    if has_percent_geometry(doc) {
        return true;
    }
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node
            .ancestors()
            .any(|a| a.is_element() && matches!(a.tag_name().name(), "defs" | "clipPath" | "mask" | "pattern"))
        {
            continue;
        }
        if node
            .attribute("stroke-width")
            .is_some_and(|v| v.trim().ends_with('%'))
            || node
                .attribute("stroke-dashoffset")
                .is_some_and(|v| v.trim().ends_with('%'))
            || node
                .attribute("stroke-dasharray")
                .is_some_and(|v| v.contains('%'))
        {
            return true;
        }
        if let Some(st) = node.attribute("style")
            && st.contains('%')
            && st.split(';').any(|d| {
                d.split_once(':').is_some_and(|(k, v)| {
                    let kl = k.trim();
                    (kl.eq_ignore_ascii_case("stroke-width")
                        || kl.eq_ignore_ascii_case("stroke-dashoffset")
                        || kl.eq_ignore_ascii_case("stroke-dasharray"))
                        && v.contains('%')
                })
            })
        {
            return true;
        }
    }
    false
}

fn parse_url_ref_id(val: &str) -> Option<&str> {
    let s = val.trim();
    let rest = s.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let rest = rest.trim_matches(|c| c == '"' || c == '\'');
    rest.strip_prefix('#')
}

fn origin_depends_on_viewbox(origin: &str) -> bool {
    if origin.contains('%') {
        return true;
    }
    let mut count = 0usize;
    for tok in origin.split_whitespace() {
        count += 1;
        if tok.eq_ignore_ascii_case("center")
            || tok.eq_ignore_ascii_case("right")
            || tok.eq_ignore_ascii_case("bottom")
        {
            return true;
        }
    }
    count == 1
}

fn is_invisible_paint_str(raw: &str) -> bool {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("transparent") {
        return true;
    }
    if let Some(hex) = s.strip_prefix('#')
        && hex.is_ascii()
    {
        if hex.len() == 4 && hex.as_bytes()[3] == b'0' {
            return true;
        }
        if hex.len() == 8 && &hex[6..8] == "00" {
            return true;
        }
    }
    let lower = s.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .or_else(|| lower.strip_prefix("hsla("))
        .or_else(|| lower.strip_prefix("hsl("))
        .and_then(|r| r.strip_suffix(')'));
    if let Some(body) = inner {
        let alpha_tok = if let Some((_, rhs)) = body.split_once('/') {
            Some(rhs.trim())
        } else {
            let parts: Vec<&str> = body.split(',').map(str::trim).collect();
            (parts.len() == 4).then(|| parts[3])
        };
        if let Some(at) = alpha_tok {
            let num = at.strip_suffix('%').unwrap_or(at).trim();
            if let Ok(v) = num.parse::<f32>()
                && v.is_finite()
                && v <= 0.0
            {
                return true;
            }
        }
    }
    false
}

fn measure_node_visual_bounds(
    node: Node<'_, '_>,
    inh: VisualInherit,
    clips: &HashMap<String, ClipDef>,
    view_box: [f32; 4],
    out: &mut BBox,
) {
    let tag = node.tag_name().name();
    if matches!(
        tag,
        "defs" | "clipPath" | "mask" | "title" | "desc" | "style" | "pattern" | "filter" | "symbol"
    ) || ANIMATION_TAGS.contains(&tag)
    {
        return;
    }
    if node
        .attribute("display")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
    {
        return;
    }
    let hidden = match node.attribute("visibility").map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") => true,
        Some(v) if v.eq_ignore_ascii_case("visible") => false,
        _ => inh.hidden,
    };

    let op = node
        .attribute("opacity")
        .and_then(parse_f32_prefix)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let opacity = inh.opacity * op;
    if opacity <= 0.01 {
        return;
    }
    let fill_opacity = node
        .attribute("fill-opacity")
        .and_then(parse_f32_prefix)
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(inh.fill_opacity);
    let stroke_opacity = node
        .attribute("stroke-opacity")
        .and_then(parse_f32_prefix)
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(inh.stroke_opacity);

    let mat = match node.attribute("transform") {
        Some(tf) => mat_mul(inh.mat, parse_svg_transform_matrix(tf)),
        None => inh.mat,
    };

    let has_fill = match node.attribute("fill").map(str::trim) {
        Some(f) if is_invisible_paint_str(f) => false,
        Some(_) => true,
        None => inh.has_fill,
    };
    let has_stroke = match node.attribute("stroke").map(str::trim) {
        Some(s) if is_invisible_paint_str(s) => false,
        Some(_) => true,
        None => inh.has_stroke,
    };
    let stroke_width = node
        .attribute("stroke-width")
        .and_then(|raw| {
            let trimmed = raw.trim();
            if let Some(pct) = trimmed.strip_suffix('%') {
                pct.trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|val| {
                        let diag = view_box[2].d_hypot(view_box[3]) / std::f32::consts::SQRT_2;
                        val / 100.0 * diag
                    })
            } else {
                parse_css_abs_length_px(trimmed).or_else(|| parse_f32_prefix(trimmed))
            }
        })
        .unwrap_or(inh.stroke_width)
        .max(0.0);

    let mut clip = inh.clip;
    if let Some(cp) = node.attribute("clip-path").and_then(parse_url_ref_id)
        && let Some(&cdef) = clips.get(cp) {
            let resolved_local = if cdef.object_bounding_box {
                node_local_bbox(node, false, view_box).map(|eb| {
                    let ew = eb.max_x - eb.min_x;
                    let eh = eb.max_y - eb.min_y;
                    BBox {
                        min_x: eb.min_x + cdef.bbox.min_x * ew,
                        min_y: eb.min_y + cdef.bbox.min_y * eh,
                        max_x: eb.min_x + cdef.bbox.max_x * ew,
                        max_y: eb.min_y + cdef.bbox.max_y * eh,
                    }
                })
            } else {
                Some(cdef.bbox)
            };
            if let Some(cb) = resolved_local {
                let world_cb = cb.transform(mat);
                clip = match clip {
                    Some(existing) => existing.intersect(world_cb),
                    None => Some(world_cb),
                };
                if clip.is_none() {
                    return;
                }
            }
        }

    if let Some(mut world) = shape_world_bbox(node, mat, view_box) {
        let tag = node.tag_name().name();
        let zero_dim_unrendered = match tag {
            "circle" => {
                let vdiag = view_box[2].d_hypot(view_box[3]) / std::f32::consts::SQRT_2;
                node.attribute("r")
                    .and_then(|s| parse_geom_len(s, vdiag))
                    .unwrap_or(0.0)
                    <= 0.0
            }
            "ellipse" => {
                let rx = node
                    .attribute("rx")
                    .and_then(|s| parse_geom_len(s, view_box[2]))
                    .unwrap_or(0.0);
                let ry = node
                    .attribute("ry")
                    .and_then(|s| parse_geom_len(s, view_box[3]))
                    .unwrap_or(0.0);
                rx <= 0.0 || ry <= 0.0
            }
            "rect" => {
                let w = node
                    .attribute("width")
                    .and_then(|s| parse_geom_len(s, view_box[2]))
                    .unwrap_or(0.0);
                let h = node
                    .attribute("height")
                    .and_then(|s| parse_geom_len(s, view_box[3]))
                    .unwrap_or(0.0);
                w <= 0.0 || h <= 0.0
            }
            _ => false,
        };
        if zero_dim_unrendered {
            return;
        }
        let filled = tag != "line" && has_fill && opacity * fill_opacity > 0.01;
        let stroked = has_stroke && stroke_width > 0.0 && opacity * stroke_opacity > 0.01;
        if !hidden && (filled || stroked) {
            if stroked {
                let inherited_attr = |attr_name: &str| -> Option<&str> {
                    node.ancestors()
                        .filter(|a| a.is_element())
                        .find_map(|a| a.attribute(attr_name))
                        .map(str::trim)
                };
                let cap = inherited_attr("stroke-linecap").unwrap_or("butt");
                let join = inherited_attr("stroke-linejoin").unwrap_or("miter");
                let miter_limit = inherited_attr("stroke-miterlimit")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v >= 1.0)
                    .unwrap_or(4.0);
                let half = stroke_width * 0.5;
                let mut exact_stroke_world: Option<BBox> = None;
                if tag == "line" {
                    let x1 = node
                        .attribute("x1")
                        .and_then(|s| parse_geom_len(s, view_box[2]))
                        .unwrap_or(0.0);
                    let y1 = node
                        .attribute("y1")
                        .and_then(|s| parse_geom_len(s, view_box[3]))
                        .unwrap_or(0.0);
                    let x2 = node
                        .attribute("x2")
                        .and_then(|s| parse_geom_len(s, view_box[2]))
                        .unwrap_or(0.0);
                    let y2 = node
                        .attribute("y2")
                        .and_then(|s| parse_geom_len(s, view_box[3]))
                        .unwrap_or(0.0);
                    let lb = open_polyline_stroke_box_transformed(
                        &[(x1, y1), (x2, y2)],
                        false,
                        cap,
                        join,
                        miter_limit,
                        half,
                        mat,
                    );
                    if lb.is_valid() {
                        exact_stroke_world = Some(lb);
                    }
                } else if (tag == "polyline" || tag == "polygon")
                    && let Some(pts_raw) = node.attribute("points")
                {
                    let pts: Vec<(f32, f32)> = svgtypes::PointsParser::from(pts_raw)
                        .map(|(x, y)| (x as f32, y as f32))
                        .collect();
                    if !pts.is_empty() {
                        let lb = open_polyline_stroke_box_transformed(
                            &pts,
                            tag == "polygon",
                            cap,
                            join,
                            miter_limit,
                            half,
                            mat,
                        );
                        if lb.is_valid() {
                            exact_stroke_world = Some(lb);
                        }
                    }
                } else if tag == "path"
                    && let Some(subs) = open_polyline_points(node, &HashMap::new(), view_box)
                {
                    let mut pb = BBox::empty();
                    for (pts, closed) in subs {
                        let lb = open_polyline_stroke_box_transformed(
                            &pts,
                            closed,
                            cap,
                            join,
                            miter_limit,
                            half,
                            mat,
                        );
                        if lb.is_valid() {
                            pb.merge(lb);
                        }
                    }
                    if pb.is_valid() {
                        exact_stroke_world = Some(pb);
                    }
                }
                if let Some(lb) = exact_stroke_world {
                    if filled {
                        world.merge(lb);
                    } else {
                        world = lb;
                    }
                } else {
                    let pad_x = stroke_width * 0.55 * mat[0].d_hypot(mat[2]);
                    let pad_y = stroke_width * 0.55 * mat[1].d_hypot(mat[3]);
                    world.min_x -= pad_x;
                    world.max_x += pad_x;
                    world.min_y -= pad_y;
                    world.max_y += pad_y;
                }
            }
            if let Some(cb) = clip {
                if let Some(clipped) = world.intersect(cb) {
                    out.merge(clipped);
                }
            } else {
                out.merge(world);
            }
        }
        return;
    }

    let mut child_mat = mat;
    let mut child_vb = view_box;
    let mut child_clip = clip;
    if tag == "svg" && node.parent().is_some_and(|p| p.is_element()) {
        let x = node
            .attribute("x")
            .and_then(|s| parse_geom_len(s, view_box[2]))
            .unwrap_or(0.0);
        let y = node
            .attribute("y")
            .and_then(|s| parse_geom_len(s, view_box[3]))
            .unwrap_or(0.0);
        let w = node
            .attribute("width")
            .and_then(|s| parse_geom_len(s, view_box[2]))
            .unwrap_or(view_box[2]);
        let h = node
            .attribute("height")
            .and_then(|s| parse_geom_len(s, view_box[3]))
            .unwrap_or(view_box[3]);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let overflow_visible = node
            .attribute("overflow")
            .is_some_and(|o| o.trim().eq_ignore_ascii_case("visible"))
            || node.attribute("style").is_some_and(|st| {
                st.split(';').any(|decl| {
                    let Some((k, v)) = decl.split_once(':') else {
                        return false;
                    };
                    k.trim().eq_ignore_ascii_case("overflow")
                        && v.trim().eq_ignore_ascii_case("visible")
                })
            });
        if !overflow_visible {
            let mut vp_box = BBox::empty();
            for (px, py) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)] {
                let (wx, wy) = mat_point(mat, px, py);
                vp_box.include_point(wx, wy);
            }
            if vp_box.is_valid() {
                child_clip = match child_clip {
                    Some(existing) => match existing.intersect(vp_box) {
                        Some(inter) => Some(inter),
                        None => return,
                    },
                    None => Some(vp_box),
                };
            }
        }
        if let Some(vb_raw) = node.attribute("viewBox") {
            match parse_strict_viewbox_str(vb_raw) {
                ParsedViewBox::ZeroDisabled => return,
                ParsedViewBox::Valid(inner_vb) => {
                    let par = node.attribute("preserveAspectRatio").unwrap_or("xMidYMid meet");
                    let sx_raw = w / inner_vb[2];
                    let sy_raw = h / inner_vb[3];
                    let (sx, sy, tx, ty) = if par.trim().eq_ignore_ascii_case("none") {
                        (
                            sx_raw,
                            sy_raw,
                            x - inner_vb[0] * sx_raw,
                            y - inner_vb[1] * sy_raw,
                        )
                    } else {
                        let s = if par.contains("slice") {
                            sx_raw.max(sy_raw)
                        } else {
                            sx_raw.min(sy_raw)
                        };
                        let ax = if par.contains("xMin") {
                            0.0
                        } else if par.contains("xMax") {
                            1.0
                        } else {
                            0.5
                        };
                        let ay = if par.contains("YMin") {
                            0.0
                        } else if par.contains("YMax") {
                            1.0
                        } else {
                            0.5
                        };
                        (
                            s,
                            s,
                            x + (w - inner_vb[2] * s) * ax - inner_vb[0] * s,
                            y + (h - inner_vb[3] * s) * ay - inner_vb[1] * s,
                        )
                    };
                    child_mat = mat_mul(mat, [sx, 0.0, 0.0, sy, tx, ty]);
                    child_vb = inner_vb;
                }
                ParsedViewBox::Missing | ParsedViewBox::Invalid => {
                    if x != 0.0 || y != 0.0 {
                        child_mat = mat_mul(mat, [1.0, 0.0, 0.0, 1.0, x, y]);
                    }
                    child_vb = [0.0, 0.0, w, h];
                }
            }
        } else if x != 0.0 || y != 0.0 {
            child_mat = mat_mul(mat, [1.0, 0.0, 0.0, 1.0, x, y]);
            child_vb = [0.0, 0.0, w, h];
        } else {
            child_vb = [0.0, 0.0, w, h];
        }
    }

    let next_inh = VisualInherit {
        mat: child_mat,
        opacity,
        fill_opacity,
        stroke_opacity,
        has_fill,
        has_stroke,
        stroke_width,
        clip: child_clip,
        hidden,
    };
    for child in node.children().filter(|c| c.is_element()) {
        measure_node_visual_bounds(child, next_inh, clips, child_vb, out);
    }
}

fn compute_frames_bleed(frames: &[String], view_box: [f32; 4]) -> f32 {
    let [vx, vy, vw, vh] = view_box;
    if vw <= 0.0 || vh <= 0.0 {
        return 0.0;
    }
    let mut union = BBox::empty();
    for frame in frames {
        let Ok(doc) = Document::parse(frame) else {
            continue;
        };
        if has_percent_geometry(&doc) {
            return 0.0;
        }
        let clips = collect_clip_paths(&doc, view_box);
        let root = doc.root_element();
        let inh = VisualInherit {
            mat: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            opacity: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            has_fill: true,
            has_stroke: false,
            stroke_width: 1.0,
            clip: None,
            hidden: false,
        };
        measure_node_visual_bounds(root, inh, &clips, view_box, &mut union);
    }
    if !union.is_valid() {
        return 0.0;
    }
    let over_l = (vx - union.min_x).max(0.0);
    let over_r = (union.max_x - (vx + vw)).max(0.0);
    let over_t = (vy - union.min_y).max(0.0);
    let over_b = (union.max_y - (vy + vh)).max(0.0);
    let max_ratio = (over_l.max(over_r) / vw).max(over_t.max(over_b) / vh);
    if max_ratio <= 0.005 {
        return 0.0;
    }
    let bleed = (max_ratio + 0.02).min(0.55);
    (bleed * 1000.0).ceil() / 1000.0
}

fn fmt_viewbox_num(v: f32) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".to_owned();
    }
    if v.abs() >= 0.01 {
        return fmt_num(v);
    }
    let s = format!("{v:.9}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" || trimmed == "0" {
        format!("{v}")
    } else {
        trimmed.to_owned()
    }
}

fn expand_svg_view_box(markup: &str, view_box: [f32; 4], bleed: f32) -> Option<String> {
    if bleed <= 0.0 {
        return Some(markup.to_owned());
    }
    let (open_start, open_end) = find_svg_open_tag_span(markup)?;
    let [vx, vy, vw, vh] = view_box;
    let new_vb = format!(
        "{} {} {} {}",
        fmt_viewbox_num(vx - bleed * vw),
        fmt_viewbox_num(vy - bleed * vh),
        fmt_viewbox_num(vw * (1.0 + 2.0 * bleed)),
        fmt_viewbox_num(vh * (1.0 + 2.0 * bleed)),
    );
    if !matches!(parse_strict_viewbox_str(&new_vb), ParsedViewBox::Valid(_)) {
        return None;
    }
    let tag = &markup[open_start..open_end];
    let scale = 1.0 + 2.0 * bleed;
    let updated = replace_or_insert_attr(tag, "viewBox", &new_vb);
    let updated = scale_px_attr_in_tag(&updated, "width", scale);
    let updated = scale_px_attr_in_tag(&updated, "height", scale);
    let mut out = String::with_capacity(markup.len() + 48);
    out.push_str(&markup[..open_start]);
    out.push_str(&updated);
    out.push_str(&markup[open_end..]);
    Some(out)
}

fn find_svg_open_tag_span(markup: &str) -> Option<(usize, usize)> {
    // R37-04: Locate the parsed root element's opening tag so namespace-prefixed roots
    // (e.g. `<s:svg xmlns:s="http://www.w3.org/2000/svg">`) expand cleanly without ever
    // touching nested `<svg>` elements.
    let doc = Document::parse(markup).ok()?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return None;
    }
    let start = root.range().start;
    let bytes = markup.as_bytes();
    let mut j = start + 1;
    let mut quote: u8 = 0;
    while j < bytes.len() {
        let b = bytes[j];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some((start, j + 1));
        }
        j += 1;
    }
    None
}

fn find_attr_value_span(tag: &str, attr_name: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let name_bytes = attr_name.as_bytes();
    let mut i = 1; // skip '<' and full tag name (e.g. "svg" or "s:svg")
    while i < bytes.len()
        && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/')
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !matches!(bytes[i], b'=' | b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/')
        {
            i += 1;
        }
        let name_end = i;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            break;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val_end = i;
        if i < bytes.len() {
            i += 1;
        }
        if &bytes[name_start..name_end] == name_bytes {
            return Some((val_start, val_end));
        }
    }
    None
}

fn replace_or_insert_attr(tag: &str, attr_name: &str, new_val: &str) -> String {
    if let Some((start, end)) = find_attr_value_span(tag, attr_name) {
        let mut out = String::with_capacity(tag.len() + new_val.len());
        out.push_str(&tag[..start]);
        out.push_str(new_val);
        out.push_str(&tag[end..]);
        return out;
    }
    let insert_at = if tag.ends_with("/>") {
        tag.len() - 2
    } else {
        tag.len() - 1
    };
    let mut out = String::with_capacity(tag.len() + attr_name.len() + new_val.len() + 4);
    out.push_str(&tag[..insert_at]);
    out.push(' ');
    out.push_str(attr_name);
    out.push_str("=\"");
    out.push_str(new_val);
    out.push('"');
    out.push_str(&tag[insert_at..]);
    out
}

fn scale_px_attr_in_tag(tag: &str, attr_name: &str, scale: f32) -> String {
    let Some((start, end)) = find_attr_value_span(tag, attr_name) else {
        return tag.to_owned();
    };
    let raw = &tag[start..end];
    let Some(val) = parse_px_attr(raw) else {
        return tag.to_owned();
    };
    let suffix = if raw.trim().to_ascii_lowercase().ends_with("px") {
        "px"
    } else {
        ""
    };
    let replacement = format!("{}{}", fmt_viewbox_num(val * scale), suffix);
    let mut out = String::with_capacity(tag.len() + 8);
    out.push_str(&tag[..start]);
    out.push_str(&replacement);
    out.push_str(&tag[end..]);
    out
}

// --- Value, path & transform interpolation ----------------------------------

fn interpolate_value(a: &str, b: &str, t: f32) -> String {
    let a = a.trim();
    let b = b.trim();
    if a == b || t <= 0.0 {
        return a.to_owned();
    }
    if t >= 1.0 {
        return b.to_owned();
    }

    // Pure numeric list (covers scalar floats, coordinates, stroke-dasharray, rotate/translate values).
    if let (Some(na), Some(nb)) = (parse_pure_numbers(a), parse_pure_numbers(b))
        && na.len() == nb.len() && !na.is_empty() {
            let mut out = String::new();
            for (i, (va, vb)) in na.iter().zip(nb.iter()).enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                let _ = write!(out, "{}", fmt_num(va + (vb - va) * t));
            }
            return out;
        }

    // Single numeric value with optional unit (e.g. `12px`, `180deg`, or `0` paired with `11px`).
    if let (Some((va, ua)), Some((vb, ub))) = (parse_num_opt_unit(a), parse_num_opt_unit(b)) {
        if ua.eq_ignore_ascii_case(ub) {
            return format!("{}{}", fmt_num(va + (vb - va) * t), ua);
        }
        let compat_px = (ua.is_empty() && ub.eq_ignore_ascii_case("px"))
            || (ua.eq_ignore_ascii_case("px") && ub.is_empty());
        if compat_px {
            return fmt_num(va + (vb - va) * t);
        }
        let zero_compat = (ua.is_empty() && va.abs() < 1e-6) || (ub.is_empty() && vb.abs() < 1e-6);
        if zero_compat {
            let unit = if ua.is_empty() { ub } else { ua };
            return format!("{}{}", fmt_num(va + (vb - va) * t), unit);
        }
    }

    // Multi-token list of numeric values with optional units (e.g. `0px 0px` -> `100px 0px` for `transform-origin`).
    let toks_a: Vec<&str> = a.split_whitespace().collect();
    let toks_b: Vec<&str> = b.split_whitespace().collect();
    if toks_a.len() == toks_b.len() && toks_a.len() > 1 {
        let mut out_parts: Vec<String> = Vec::with_capacity(toks_a.len());
        let mut all_ok = true;
        for (&ta, &tb) in toks_a.iter().zip(toks_b.iter()) {
            if let (Some((va, ua)), Some((vb, ub))) = (parse_num_opt_unit(ta), parse_num_opt_unit(tb))
            {
                if ua.eq_ignore_ascii_case(ub) {
                    out_parts.push(format!("{}{}", fmt_num(va + (vb - va) * t), ua));
                } else if (ua.is_empty() && ub.eq_ignore_ascii_case("px"))
                    || (ua.eq_ignore_ascii_case("px") && ub.is_empty())
                {
                    out_parts.push(fmt_num(va + (vb - va) * t));
                } else if (ua.is_empty() && va.abs() < 1e-6) || (ub.is_empty() && vb.abs() < 1e-6) {
                    let unit = if ua.is_empty() { ub } else { ua };
                    out_parts.push(format!("{}{}", fmt_num(va + (vb - va) * t), unit));
                } else {
                    all_ok = false;
                    break;
                }
            } else {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            return out_parts.join(" ");
        }
    }

    // Fallback: discrete step at midpoint.
    if t < 0.5 { a.to_owned() } else { b.to_owned() }
}

fn paced_times_from_distances(dists: &[f64]) -> Vec<f32> {
    let n = dists.len() + 1;
    if n <= 1 {
        return vec![0.0];
    }
    let total: f64 = dists.iter().copied().sum();
    if !total.is_finite() || total <= 1e-9 {
        return (0..n).map(|i| i as f32 / (n - 1) as f32).collect();
    }
    let mut times = Vec::with_capacity(n);
    times.push(0.0);
    let mut acc = 0.0f64;
    for &d in &dists[..dists.len() - 1] {
        acc += d;
        times.push((acc / total).clamp(0.0, 1.0) as f32);
    }
    times.push(1.0);
    times
}

fn compute_paced_key_times_str<'a>(
    n: usize,
    get_val: &dyn Fn(usize) -> &'a str,
    is_rotate: bool,
) -> Option<Vec<f32>> {
    if n <= 1 {
        return Some(vec![0.0]);
    }
    if n == 2 {
        return Some(vec![0.0, 1.0]);
    }
    // Try pure numeric lists first (scalars, coordinates, transforms, dasharrays).
    let mut num_lists: Vec<Vec<f32>> = Vec::with_capacity(n);
    let mut all_pure = true;
    for i in 0..n {
        let Some(nums) = parse_pure_numbers(get_val(i).trim()) else {
            all_pure = false;
            break;
        };
        if nums.is_empty() || (!is_rotate && i > 0 && nums.len() != num_lists[0].len()) {
            all_pure = false;
            break;
        }
        num_lists.push(nums);
    }
    if all_pure {
        let mut dists = Vec::with_capacity(n - 1);
        for w in num_lists.windows(2) {
            if is_rotate {
                // SVG Animations §2.8: paced distance for `rotate` is `|angle_b - angle_a|` only.
                dists.push((f64::from(w[1][0]) - f64::from(w[0][0])).abs());
            } else {
                let sum_sq: f64 = w[0]
                    .iter()
                    .zip(w[1].iter())
                    .map(|(&a, &b)| {
                        let d = f64::from(b) - f64::from(a);
                        d * d
                    })
                    .sum();
                dists.push(sum_sq.sqrt());
            }
        }
        return Some(paced_times_from_distances(&dists));
    }
    // Single numeric value with compatible unit (e.g. `12px`, `180deg`).
    let mut scalars: Vec<f32> = Vec::with_capacity(n);
    let mut unit: Option<&str> = None;
    for i in 0..n {
        let (v, u) = parse_num_opt_unit(get_val(i).trim())?;
        if !u.is_empty() {
            if let Some(prev_u) = unit {
                if !prev_u.eq_ignore_ascii_case(u) {
                    return None;
                }
            } else {
                unit = Some(u);
            }
        }
        scalars.push(v);
    }
    let dists: Vec<f64> = scalars
        .windows(2)
        .map(|w| (f64::from(w[1]) - f64::from(w[0])).abs())
        .collect();
    Some(paced_times_from_distances(&dists))
}

fn ir_track_value_distance(
    a: &vecanim_ir::IrTrackValue,
    b: &vecanim_ir::IrTrackValue,
    is_rotate: bool,
) -> Option<f64> {
    use vecanim_ir::{IrColor, IrTrackValue};
    if is_rotate {
        let angle_of = |v: &IrTrackValue| match v {
            IrTrackValue::Scalar(deg) => Some(f64::from(*deg)),
            IrTrackValue::Vec3(v) => Some(f64::from(v[0])),
            _ => None,
        };
        return Some((angle_of(b)? - angle_of(a)?).abs());
    }
    let euclid = |xs: &[f32], ys: &[f32]| -> Option<f64> {
        if xs.len() != ys.len() || xs.is_empty() {
            return None;
        }
        let sum_sq: f64 = xs
            .iter()
            .zip(ys.iter())
            .map(|(&u, &v)| {
                let d = f64::from(v) - f64::from(u);
                d * d
            })
            .sum();
        Some(sum_sq.sqrt())
    };
    match (a, b) {
        (IrTrackValue::Scalar(x), IrTrackValue::Scalar(y)) => {
            Some((f64::from(*y) - f64::from(*x)).abs())
        }
        (IrTrackValue::Vec2(x), IrTrackValue::Vec2(y)) => euclid(x, y),
        (IrTrackValue::Vec3(x), IrTrackValue::Vec3(y)) => euclid(x, y),
        (IrTrackValue::Vec4(x), IrTrackValue::Vec4(y)) => euclid(x, y),
        (IrTrackValue::Mat6(x), IrTrackValue::Mat6(y)) => euclid(x, y),
        (IrTrackValue::FloatList(x), IrTrackValue::FloatList(y)) => euclid(x, y),
        (IrTrackValue::Color(IrColor::Rgba(ca)), IrTrackValue::Color(IrColor::Rgba(cb))) => {
            let [ra, ga, ba, aa] = IrColor::Rgba(*ca).resolve([0; 4]);
            let [rb, gb, bb, ab] = IrColor::Rgba(*cb).resolve([0; 4]);
            euclid(
                &[f32::from(ra), f32::from(ga), f32::from(ba), f32::from(aa)],
                &[f32::from(rb), f32::from(gb), f32::from(bb), f32::from(ab)],
            )
        }
        _ => None,
    }
}

fn compute_paced_key_times_ir(
    vals: &[vecanim_ir::IrTrackValue],
    is_rotate: bool,
) -> Option<Vec<f32>> {
    let n = vals.len();
    if n <= 1 {
        return Some(vec![0.0]);
    }
    if n == 2 {
        return Some(vec![0.0, 1.0]);
    }
    let mut dists = Vec::with_capacity(n - 1);
    for w in vals.windows(2) {
        dists.push(ir_track_value_distance(&w[0], &w[1], is_rotate)?);
    }
    Some(paced_times_from_distances(&dists))
}

/// Smoothly interpolates two SVG path `d` strings when they share identical command structure
/// and compatible discrete arc flags (`large-arc-flag` / `sweep-flag`).
fn interpolate_path_d(a: &str, b: &str, t: f32) -> String {
    let a = a.trim();
    let b = b.trim();
    if a == b || t <= 0.0 {
        return a.to_owned();
    }
    if t >= 1.0 {
        return b.to_owned();
    }
    let ta = tokenize_path_d(a);
    let tb = tokenize_path_d(b);
    if ta.len() != tb.len() || ta.is_empty() {
        return if t < 0.5 { a.to_owned() } else { b.to_owned() };
    }
    let mut out = String::with_capacity(a.len().max(b.len()));
    let mut cur_cmd = '\0';
    let mut arg_idx = 0usize;
    for (idx, (pa, pb)) in ta.iter().zip(tb.iter()).enumerate() {
        match (pa, pb) {
            (PathTok::Cmd(ca), PathTok::Cmd(cb)) if ca == cb => {
                if idx > 0 {
                    out.push(' ');
                }
                out.push(*ca);
                cur_cmd = *ca;
                arg_idx = 0;
            }
            (PathTok::Num(va), PathTok::Num(vb)) => {
                if idx > 0 && matches!(ta[idx - 1], PathTok::Num(_)) {
                    out.push(' ');
                }
                if matches!(cur_cmd, 'A' | 'a') && matches!(arg_idx % 7, 3 | 4) {
                    let flag = va + (vb - va) * t;
                    out.push(if flag != 0.0 { '1' } else { '0' });
                } else {
                    out.push_str(&fmt_num(va + (vb - va) * t));
                }
                arg_idx += 1;
            }
            _ => return if t < 0.5 { a.to_owned() } else { b.to_owned() },
        }
    }
    out
}

enum PathTok {
    Cmd(char),
    Num(f32),
}

fn path_cmd_arity(cmd: u8) -> usize {
    match cmd {
        b'Z' | b'z' => 0,
        b'H' | b'h' | b'V' | b'v' => 1,
        b'M' | b'm' | b'L' | b'l' | b'T' | b't' => 2,
        b'S' | b's' | b'Q' | b'q' => 4,
        b'C' | b'c' => 6,
        b'A' | b'a' => 7,
        _ => 0,
    }
}

fn tokenize_path_d(d: &str) -> Vec<PathTok> {
    let mut out = Vec::new();
    let bytes = d.as_bytes();
    let mut pos = 0;
    let mut cur_cmd = b'\0';
    let mut arg_idx = 0usize;
    while pos < bytes.len() {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\n' | b'\r' | b',') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos].is_ascii_alphabetic() {
            cur_cmd = bytes[pos];
            arg_idx = 0;
            out.push(PathTok::Cmd(cur_cmd as char));
            pos += 1;
            continue;
        }
        let arity = path_cmd_arity(cur_cmd);
        if arity == 0 {
            return Vec::new();
        }
        if arg_idx == arity {
            let next_cmd = match cur_cmd {
                b'M' => b'L',
                b'm' => b'l',
                other => other,
            };
            cur_cmd = next_cmd;
            arg_idx = 0;
            out.push(PathTok::Cmd(cur_cmd as char));
        }
        // SVG allows compact arc flags with no separator (e.g. `A10 10 0 0120 0`).
        if matches!(cur_cmd, b'A' | b'a') && matches!(arg_idx % 7, 3 | 4) {
            match bytes[pos] {
                b'0' => {
                    out.push(PathTok::Num(0.0));
                    pos += 1;
                    arg_idx += 1;
                    continue;
                }
                b'1' => {
                    out.push(PathTok::Num(1.0));
                    pos += 1;
                    arg_idx += 1;
                    continue;
                }
                _ => return Vec::new(),
            }
        }
        let start = pos;
        if matches!(bytes[pos], b'+' | b'-') {
            pos += 1;
        }
        let mut has_dot = false;
        let mut in_exp = false;
        while pos < bytes.len() {
            match bytes[pos] {
                b'0'..=b'9' => pos += 1,
                b'.' if !has_dot && !in_exp => {
                    has_dot = true;
                    pos += 1;
                }
                b'e' | b'E' if !in_exp => {
                    in_exp = true;
                    pos += 1;
                    if pos < bytes.len() && matches!(bytes[pos], b'+' | b'-') {
                        pos += 1;
                    }
                }
                _ => break,
            }
        }
        if pos == start {
            return Vec::new();
        }
        let Ok(v) = d[start..pos].parse::<f32>() else {
            return Vec::new();
        };
        out.push(PathTok::Num(v));
        arg_idx += 1;
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct TransformArg {
    value: f32,
    is_percent: bool,
}

impl TransformArg {
    const fn num(value: f32) -> Self {
        Self {
            value,
            is_percent: false,
        }
    }
}

fn identity_transform_func(n: &str, args: &[TransformArg]) -> (String, Vec<TransformArg>) {
    (
        n.to_owned(),
        args.iter()
            .enumerate()
            .map(|(i, arg)| TransformArg {
                value: if n == "rotate" && i >= 1 {
                    arg.value
                } else {
                    default_transform_arg(n, i)
                },
                is_percent: arg.is_percent,
            })
            .collect(),
    )
}

fn decompose_2d_affine(m: [f32; 6]) -> Option<(f32, f32, f32, f32, f32, f32)> {
    let [a, b, c, d, e, f] = m;
    if !m.iter().all(|v| v.is_finite()) || (a * d - b * c).abs() <= 1e-12 {
        return None;
    }
    let mut scale_x = a.d_hypot(b);
    let (mut r0x, mut r0y) = if scale_x > 1e-12 {
        (a / scale_x, b / scale_x)
    } else {
        (1.0, 0.0)
    };
    let mut shear = r0x * c + r0y * d;
    let mut r1x = c - r0x * shear;
    let mut r1y = d - r0y * shear;
    let mut scale_y = r1x.d_hypot(r1y);
    if scale_y > 1e-12 {
        r1x /= scale_y;
        r1y /= scale_y;
        shear /= scale_y;
    } else {
        r1x = -r0y;
        r1y = r0x;
        shear = 0.0;
    }
    if r0x * r1y - r0y * r1x < 0.0 {
        // Per CSS Transforms 1 §20.1.3, flip X when a < d, otherwise flip Y (preserving 0deg vertical flips).
        if a < d {
            scale_x = -scale_x;
            r0x = -r0x;
            r0y = -r0y;
            shear = -shear;
        } else {
            scale_y = -scale_y;
            shear = -shear;
        }
    }
    let angle = r0y.d_atan2(r0x);
    Some((e, f, scale_x, scale_y, shear, angle))
}

fn interpolate_2d_matrix(ma: [f32; 6], mb: [f32; 6], t: f32) -> [f32; 6] {
    let (Some(mut da), Some(db)) = (decompose_2d_affine(ma), decompose_2d_affine(mb)) else {
        return if t < 0.5 { ma } else { mb };
    };
    // Per CSS Transforms 1 §20.1.3: align opposite-axis reflections (e.g. (-1,1) vs (1,-1))
    // by flipping both scale axes and adding 180deg rotation so interpolation stays non-degenerate.
    if (da.2 < 0.0 && db.3 < 0.0) || (da.3 < 0.0 && db.2 < 0.0) {
        da.2 = -da.2;
        da.3 = -da.3;
        da.5 += if da.5 < 0.0 {
            std::f32::consts::PI
        } else {
            -std::f32::consts::PI
        };
    }
    let tx = da.0 + (db.0 - da.0) * t;
    let ty = da.1 + (db.1 - da.1) * t;
    let sx = da.2 + (db.2 - da.2) * t;
    let sy = da.3 + (db.3 - da.3) * t;
    let sh = da.4 + (db.4 - da.4) * t;
    let mut delta_ang = db.5 - da.5;
    if delta_ang > std::f32::consts::PI {
        delta_ang -= 2.0 * std::f32::consts::PI;
    } else if delta_ang < -std::f32::consts::PI {
        delta_ang += 2.0 * std::f32::consts::PI;
    }
    let ang = da.5 + delta_ang * t;
    let (sin, cos) = ang.d_sin_cos();
    [
        cos * sx,
        sin * sx,
        (cos * sh - sin) * sy,
        (sin * sh + cos) * sy,
        tx,
        ty,
    ]
}

fn transform_funcs_to_matrix(funcs: &[(String, Vec<TransformArg>)], ref_size: (f32, f32)) -> [f32; 6] {
    let mut parts = Vec::with_capacity(funcs.len());
    for (name, args) in funcs {
        let mut formatted = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            if arg.is_percent && (name == "translate" || name == "translate3d") {
                let ref_dim = if i == 0 { ref_size.0 } else { ref_size.1 };
                formatted.push(fmt_matrix_num(arg.value / 100.0 * ref_dim));
            } else {
                let unit = if ((name == "rotate" || name == "rotatez") && i == 0)
                    || name.starts_with("skew")
                {
                    "deg"
                } else {
                    ""
                };
                formatted.push(format!("{}{unit}", fmt_matrix_num(arg.value)));
            }
        }
        parts.push(format!("{}({})", name, formatted.join(",")));
    }
    parse_svg_transform_matrix(&parts.join(" "))
}

fn interpolate_css_transform(a: &str, b: &str, t: f32, ref_size: (f32, f32)) -> String {
    let mut fa: Vec<(String, Vec<TransformArg>)> = parse_css_transform_functions(a)
        .into_iter()
        .map(canonicalize_transform_func)
        .collect();
    let mut fb: Vec<(String, Vec<TransformArg>)> = parse_css_transform_functions(b)
        .into_iter()
        .map(canonicalize_transform_func)
        .collect();
    if fa.is_empty() && !fb.is_empty() && a.trim().eq_ignore_ascii_case("none") {
        fa = fb.iter().map(|(n, args)| identity_transform_func(n, args)).collect();
    } else if fb.is_empty() && !fa.is_empty() && b.trim().eq_ignore_ascii_case("none") {
        fb = fa.iter().map(|(n, args)| identity_transform_func(n, args)).collect();
    } else if !fa.is_empty() && !fb.is_empty() && fa.len() != fb.len() {
        // Per CSS Transforms §12, if the shorter list matches the prefix of the longer list,
        // pad the shorter list with corresponding identity transform functions.
        let min_len = fa.len().min(fb.len());
        if fa[..min_len]
            .iter()
            .zip(&fb[..min_len])
            .all(|((na, _), (nb, _))| na == nb)
        {
            if fa.len() < fb.len() {
                for (n, args) in &fb[min_len..] {
                    fa.push(identity_transform_func(n, args));
                }
            } else {
                for (n, args) in &fa[min_len..] {
                    fb.push(identity_transform_func(n, args));
                }
            }
        }
    }
    if !fa.is_empty() && !fb.is_empty() {
        // Per CSS Transforms §12, interpolate the longest matching prefix function-by-function
        // (preserving full rotation turns like `rotate(0deg) -> rotate(360deg)`), and interpolate
        // any remaining mismatched suffix via 2D matrix decomposition.
        let prefix_len = fa
            .iter()
            .zip(&fb)
            .take_while(|((na, _), (nb, _))| na == nb)
            .count();
        let mut parts = Vec::with_capacity(prefix_len + 1);
        for ((name, aa), (_, ab)) in fa[..prefix_len].iter().zip(&fb[..prefix_len]) {
            if name == "matrix" && aa.len() == 6 && ab.len() == 6 {
                let ma = [
                    aa[0].value, aa[1].value, aa[2].value, aa[3].value, aa[4].value, aa[5].value,
                ];
                let mb = [
                    ab[0].value, ab[1].value, ab[2].value, ab[3].value, ab[4].value, ab[5].value,
                ];
                let m = interpolate_2d_matrix(ma, mb, t);
                parts.push(format!(
                    "matrix({},{},{},{},{},{})",
                    fmt_matrix_num(m[0]),
                    fmt_matrix_num(m[1]),
                    fmt_matrix_num(m[2]),
                    fmt_matrix_num(m[3]),
                    fmt_matrix_num(m[4]),
                    fmt_matrix_num(m[5])
                ));
                continue;
            }
            let len = aa.len().max(ab.len());
            let mut formatted = Vec::with_capacity(len);
            for i in 0..len {
                let da = TransformArg::num(default_transform_arg(name, i));
                let ta = aa.get(i).copied().unwrap_or(da);
                let tb = ab.get(i).copied().unwrap_or(da);
                let (val, is_pct) = if name == "translate" || name == "translate3d" {
                    if ta.is_percent && tb.is_percent {
                        (ta.value + (tb.value - ta.value) * t, true)
                    } else if ta.is_percent && tb.value.abs() <= 1e-6 {
                        (ta.value * (1.0 - t), true)
                    } else if tb.is_percent && ta.value.abs() <= 1e-6 {
                        (tb.value * t, true)
                    } else if ta.is_percent || tb.is_percent {
                        let ref_dim = if i == 0 { ref_size.0 } else { ref_size.1 };
                        let ua = if ta.is_percent {
                            ta.value / 100.0 * ref_dim
                        } else {
                            ta.value
                        };
                        let ub = if tb.is_percent {
                            tb.value / 100.0 * ref_dim
                        } else {
                            tb.value
                        };
                        (ua + (ub - ua) * t, false)
                    } else {
                        (ta.value + (tb.value - ta.value) * t, false)
                    }
                } else {
                    (ta.value + (tb.value - ta.value) * t, false)
                };
                let unit = if ((name == "rotate" || name == "rotatez") && i == 0)
                    || name.starts_with("skew")
                {
                    "deg"
                } else if is_pct {
                    "%"
                } else {
                    ""
                };
                let formatted_val = if name.starts_with("scale") {
                    fmt_scale_num(val)
                } else {
                    fmt_num(val)
                };
                formatted.push(format!("{formatted_val}{unit}"));
            }
            parts.push(format!("{}({})", name, formatted.join(",")));
        }
        if prefix_len < fa.len() || prefix_len < fb.len() {
            let ma = if prefix_len < fa.len() {
                transform_funcs_to_matrix(&fa[prefix_len..], ref_size)
            } else {
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
            };
            let mb = if prefix_len < fb.len() {
                transform_funcs_to_matrix(&fb[prefix_len..], ref_size)
            } else {
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
            };
            let m = interpolate_2d_matrix(ma, mb, t);
            parts.push(format!(
                "matrix({},{},{},{},{},{})",
                fmt_matrix_num(m[0]),
                fmt_matrix_num(m[1]),
                fmt_matrix_num(m[2]),
                fmt_matrix_num(m[3]),
                fmt_matrix_num(m[4]),
                fmt_matrix_num(m[5])
            ));
        }
        return parts.join(" ");
    }
    if t < 0.5 { a.to_owned() } else { b.to_owned() }
}

fn canonicalize_transform_func(
    (name, args): (String, Vec<TransformArg>),
) -> (String, Vec<TransformArg>) {
    match name.as_str() {
        "translatex" => (
            "translate".to_owned(),
            vec![
                args.first().copied().unwrap_or(TransformArg::num(0.0)),
                TransformArg::num(0.0),
            ],
        ),
        "translatey" => (
            "translate".to_owned(),
            vec![
                TransformArg::num(0.0),
                args.first().copied().unwrap_or(TransformArg::num(0.0)),
            ],
        ),
        "translate" => (
            "translate".to_owned(),
            vec![
                args.first().copied().unwrap_or(TransformArg::num(0.0)),
                args.get(1).copied().unwrap_or(TransformArg::num(0.0)),
            ],
        ),
        "scalex" => (
            "scale".to_owned(),
            vec![
                args.first().copied().unwrap_or(TransformArg::num(1.0)),
                TransformArg::num(1.0),
            ],
        ),
        "scaley" => (
            "scale".to_owned(),
            vec![
                TransformArg::num(1.0),
                args.first().copied().unwrap_or(TransformArg::num(1.0)),
            ],
        ),
        "scale" => {
            let sx = args.first().copied().unwrap_or(TransformArg::num(1.0));
            let sy = args.get(1).copied().unwrap_or(sx);
            ("scale".to_owned(), vec![sx, sy])
        }
        "translate3d"
            if args.len() == 3 && !args[2].is_percent && args[2].value.abs() <= 1e-6 =>
        {
            ("translate".to_owned(), vec![args[0], args[1]])
        }
        "scale3d" if args.len() == 3 && (args[2].value - 1.0).abs() <= 1e-6 => {
            ("scale".to_owned(), vec![args[0], args[1]])
        }
        "rotatez" => ("rotate".to_owned(), args),
        _ => (name, args),
    }
}

fn default_transform_arg(name: &str, idx: usize) -> f32 {
    if name.starts_with("scale") {
        1.0
    } else if name == "matrix" && matches!(idx, 0 | 3) {
        1.0
    } else if name == "matrix3d" && matches!(idx, 0 | 5 | 10 | 15) {
        1.0
    } else {
        0.0
    }
}

fn parse_css_angle_deg(tok: &str) -> Option<f32> {
    let (val, unit) = parse_num_opt_unit(tok)?;
    if unit.is_empty() || unit.eq_ignore_ascii_case("deg") {
        Some(val)
    } else if unit.eq_ignore_ascii_case("turn") {
        Some(val * 360.0)
    } else if unit.eq_ignore_ascii_case("rad") {
        Some(val.to_degrees())
    } else if unit.eq_ignore_ascii_case("grad") {
        Some(val * 0.9)
    } else {
        None
    }
}

fn parse_css_angle_list_deg(input: &str) -> Vec<TransformArg> {
    let mut out = Vec::new();
    for tok in split_css_func_args(input) {
        let deg = if tok.len() >= 5 && tok.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
            crate::css::eval_css_calc_angle_deg(tok)
        } else {
            parse_css_angle_deg(tok)
        };
        if let Some(d) = deg {
            out.push(TransformArg::num(d));
        } else {
            return Vec::new();
        }
    }
    out
}

fn split_css_func_args(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                if start.is_none() {
                    start = Some(idx);
                }
                depth += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
            }
            b',' if depth == 0 => {
                if let Some(s) = start.take() {
                    let slice = input[s..idx].trim();
                    if !slice.is_empty() {
                        parts.push(slice);
                    }
                }
            }
            c if depth == 0 && c.is_ascii_whitespace() => {
                if let Some(s) = start.take() {
                    let slice = input[s..idx].trim();
                    if !slice.is_empty() {
                        parts.push(slice);
                    }
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = start {
        let slice = input[s..].trim();
        if !slice.is_empty() {
            parts.push(slice);
        }
    }
    parts
}

fn parse_css_translate_args(input: &str) -> Option<Vec<TransformArg>> {
    let tokens = split_css_func_args(input);
    if tokens.is_empty() {
        return None;
    }
    tokens
        .into_iter()
        .map(|tok| {
            if let Some((px, _)) = crate::css::eval_css_calc_px(tok, None) {
                return Some(TransformArg {
                    value: px,
                    is_percent: false,
                });
            }
            let (value, unit) = parse_num_opt_unit(tok)?;
            if unit == "%" {
                Some(TransformArg {
                    value,
                    is_percent: true,
                })
            } else {
                let px = parse_css_abs_length_px(tok)?;
                Some(TransformArg {
                    value: px,
                    is_percent: false,
                })
            }
        })
        .collect()
}

fn parse_css_scale_args(input: &str) -> Option<Vec<TransformArg>> {
    let tokens = split_css_func_args(input);
    if tokens.is_empty() {
        return None;
    }
    tokens
        .into_iter()
        .map(|tok| {
            let (value, unit) = parse_num_opt_unit(tok)?;
            if unit.is_empty() {
                Some(TransformArg::num(value))
            } else if unit == "%" {
                Some(TransformArg::num(value / 100.0))
            } else {
                None
            }
        })
        .collect()
}

fn find_matching_paren(s: &str, open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    for (idx, &b) in bytes[open..].iter().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(open + idx);
            }
        }
    }
    None
}

fn parse_css_transform_functions(input: &str) -> Vec<(String, Vec<TransformArg>)> {
    let mut out = Vec::new();
    let mut rest = input.trim();
    while !rest.is_empty() {
        let Some(open) = rest.find('(') else {
            return Vec::new();
        };
        let Some(close) = find_matching_paren(rest, open) else {
            return Vec::new();
        };
        let name = rest[..open].trim().to_ascii_lowercase();
        let inner = &rest[open + 1..close];
        let args = if matches!(name.as_str(), "rotate" | "rotatez" | "skew" | "skewx" | "skewy") {
            let angles = parse_css_angle_list_deg(inner);
            if angles.is_empty() {
                let nums: Vec<TransformArg> = parse_number_list(inner)
                    .into_iter()
                    .map(TransformArg::num)
                    .collect();
                if nums.is_empty() {
                    return Vec::new();
                }
                nums
            } else {
                angles
            }
        } else if matches!(
            name.as_str(),
            "translate" | "translatex" | "translatey" | "translate3d"
        ) {
            let Some(parsed) = parse_css_translate_args(inner) else {
                return Vec::new();
            };
            parsed
        } else if matches!(name.as_str(), "scale" | "scalex" | "scaley" | "scale3d") {
            let Some(parsed) = parse_css_scale_args(inner) else {
                return Vec::new();
            };
            parsed
        } else {
            parse_number_list(inner)
                .into_iter()
                .map(TransformArg::num)
                .collect()
        };
        if !name.is_empty() {
            out.push((name, args));
        }
        rest = rest[close + 1..].trim();
    }
    out
}

// --- Low-level parsing helpers ----------------------------------------------

fn sort_and_dedup_smil_begins(list: &mut Vec<SmilBegin>) {
    list.sort_by_key(|b| b.time);
    let mut write = 0usize;
    for read in 0..list.len() {
        let cur = list[read];
        if write > 0 && list[write - 1].time == cur.time {
            list[write - 1].strict_after = match (list[write - 1].strict_after, cur.strict_after) {
                (None, _) | (_, None) => None,
                (Some(a), Some(b)) => Some(a.min(b)),
            };
            list[write - 1].is_cyclic |= cur.is_cyclic;
        } else {
            list[write] = cur;
            write += 1;
        }
    }
    list.truncate(write);
}

fn parse_begin_first(
    raw: Option<&str>,
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
) -> Option<SmilBegin> {
    let first = raw?.trim().split(';').next()?.trim();
    parse_begin_token(first, id_timings)
}

fn parse_begin_all(
    raw: Option<&str>,
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
) -> Vec<SmilBegin> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tok in raw.split(';') {
        parse_begin_token_all(tok.trim(), id_timings, &mut out);
    }
    sort_and_dedup_smil_begins(&mut out);
    out.truncate(MAX_SMIL_INSTANCES);
    out
}

fn parse_begin_token(
    token: &str,
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
) -> Option<SmilBegin> {
    let mut out = Vec::new();
    parse_begin_token_all(token, id_timings, &mut out);
    out.into_iter().next()
}

fn parse_begin_token_all(
    token: &str,
    id_timings: &HashMap<String, Vec<SmilIdEntry>>,
    out: &mut Vec<SmilBegin>,
) {
    let token = token.trim();
    if token.is_empty() {
        return;
    }
    if let Some(t) = SmilTime::parse_finite_clock(token) {
        out.push(SmilBegin {
            time: t,
            strict_after: None,
            is_cyclic: false,
        });
        return;
    }
    // Resolve `id.end+0.2s`, `id.end-0.1s`, `id.begin+0.1s` across all intervals of `id`.
    if let Some((id, tail)) = token.split_once('.') {
        let Some(intervals) = id_timings.get(id.trim()) else {
            return;
        };
        let (is_end, rest) = if let Some(r) = tail.strip_prefix("end") {
            (true, r.trim())
        } else if let Some(r) = tail.strip_prefix("begin") {
            (false, r.trim())
        } else {
            return;
        };
        let offset = if rest.is_empty() {
            SmilTime::ZERO
        } else {
            SmilTime::parse_finite_clock(rest).unwrap_or(SmilTime::ZERO)
        };
        for entry in intervals {
            let base = if is_end { entry.end } else { entry.begin };
            if base.is_finite() {
                let strict_after = if is_end && entry.has_pos_dur && entry.begin.is_finite() {
                    Some(entry.begin.add(offset))
                } else if !is_end {
                    entry.begin_strict_after.map(|sa| sa.add(offset))
                } else {
                    None
                };
                out.push(SmilBegin {
                    time: base.add(offset),
                    strict_after,
                    is_cyclic: entry.is_cyclic,
                });
            }
        }
    }
}

fn parse_duration_f64(raw: Option<&str>) -> Option<f64> {
    let s = raw?.trim();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"ms") {
        return s[..bytes.len() - 2]
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v / 1000.0);
    }
    if bytes.last().is_some_and(|b| b.eq_ignore_ascii_case(&b's')) {
        return s[..bytes.len() - 1]
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite());
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_css_easing(tok: &str) -> Option<CssEasing> {
    let lower = tok.trim().to_ascii_lowercase();
    match lower.as_str() {
        "linear" => Some(CssEasing::CubicBezier(0.0, 0.0, 1.0, 1.0)),
        "ease" => Some(CssEasing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        "ease-in" => Some(CssEasing::CubicBezier(0.42, 0.0, 1.0, 1.0)),
        "ease-out" => Some(CssEasing::CubicBezier(0.0, 0.0, 0.58, 1.0)),
        "ease-in-out" => Some(CssEasing::CubicBezier(0.42, 0.0, 0.58, 1.0)),
        "step-start" => Some(CssEasing::Steps {
            count: 1,
            position: StepPosition::JumpStart,
        }),
        "step-end" => Some(CssEasing::Steps {
            count: 1,
            position: StepPosition::JumpEnd,
        }),
        _ => {
            if let Some(inner) = lower.strip_prefix("cubic-bezier(").and_then(|s| s.strip_suffix(')')) {
                let nums = parse_number_list(inner);
                if nums.len() == 4 {
                    return Some(CssEasing::CubicBezier(nums[0], nums[1], nums[2], nums[3]));
                }
                return None;
            }
            if let Some(inner) = lower.strip_prefix("steps(").and_then(|s| s.strip_suffix(')')) {
                let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                let count = parts.first()?.parse::<u32>().ok()?;
                if count == 0 {
                    return None;
                }
                let position = match parts.get(1).copied() {
                    None | Some("end") | Some("jump-end") => StepPosition::JumpEnd,
                    Some("start") | Some("jump-start") => StepPosition::JumpStart,
                    Some("jump-both") => StepPosition::JumpBoth,
                    Some("jump-none") => {
                        if count < 2 {
                            return None;
                        }
                        StepPosition::JumpNone
                    }
                    _ => return None,
                };
                return Some(CssEasing::Steps { count, position });
            }
            None
        }
    }
}

fn parse_pure_numbers(s: &str) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    for tok in s.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        let val = tok.parse::<f32>().ok()?;
        out.push(val);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_number_list(s: &str) -> Vec<f32> {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|tok| !tok.is_empty())
        .filter_map(parse_f32_prefix)
        .collect()
}

fn parse_px_attr(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let num_str = if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
        trimmed[..bytes.len() - 2].trim()
    } else {
        trimmed
    };
    let val = num_str.parse::<f32>().ok()?;
    if val.is_finite() && val > 0.0 {
        Some(val)
    } else {
        None
    }
}

fn split_css_ws_tokens(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut depth = 0u32;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b if b.is_ascii_whitespace() && depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push(&raw[start..i]);
    }
    out
}

fn scan_css_number_prefix(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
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
    // Consume exponent `e`/`E` only when followed by optional sign + digit so `1em`/`1ex` keep their units.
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
    Some(i)
}

fn parse_f32_prefix(s: &str) -> Option<f32> {
    let s = s.trim();
    let end = scan_css_number_prefix(s)?;
    s[..end].parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_num_opt_unit(s: &str) -> Option<(f32, &str)> {
    let s = s.trim();
    let end = scan_css_number_prefix(s)?;
    let val = s[..end].parse::<f32>().ok().filter(|v| v.is_finite())?;
    let unit = &s[end..];
    if unit.is_empty() || unit == "%" {
        return Some((val, unit));
    }
    let bytes = unit.as_bytes();
    if !bytes[0].is_ascii_alphabetic()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return None;
    }
    Some((val, unit))
}

fn parse_num_with_unit(s: &str) -> Option<(f32, &str)> {
    let (val, unit) = parse_num_opt_unit(s)?;
    if unit.is_empty() {
        return None;
    }
    Some((val, unit))
}

fn fmt_scale_num(v: f32) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".to_owned();
    }
    if v.abs() >= 1e-2 {
        return fmt_num(v);
    }
    let s = format!("{v}");
    if s == "-0" { "0".to_owned() } else { s }
}

fn fmt_matrix_num(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let rounded = if v.abs() < 1e-7 {
        0.0
    } else {
        (f64::from(v) * 1_000_000.0).round() / 1_000_000.0
    };
    let mut s = format!("{rounded:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".to_owned() } else { s }
}

fn fmt_num(v: f32) -> String {
    let rounded = if v.abs() < 1e-4 { 0.0 } else { (v * 1000.0).round() / 1000.0 };
    let mut s = format!("{rounded:.3}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".to_owned() } else { s }
}

fn parse_declarations_ordered(body: &str) -> Vec<(String, String, bool)> {
    parse_css_decls(body)
        .into_iter()
        .filter(|d| !d.name.is_empty() && !d.value.is_empty())
        .map(|d| (d.name, d.value.to_owned(), d.important))
        .collect()
}

fn parse_declarations(body: &str) -> HashMap<String, String> {
    parse_declarations_ordered(body)
        .into_iter()
        .filter(|(_, _, imp)| !*imp)
        .map(|(k, v, _)| (k, v))
        .collect()
}

fn is_css_presentation_prop(prop: &str) -> bool {
    matches!(
        prop.to_ascii_lowercase().as_str(),
        "opacity"
            | "fill"
            | "stroke"
            | "fill-opacity"
            | "stroke-opacity"
            | "stroke-dashoffset"
            | "stroke-dasharray"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "visibility"
            | "display"
            | "stop-color"
            | "stop-opacity"
            | "color"
    )
}

fn css_binding_active_at(anim: &CssAnimBinding, time: f32) -> bool {
    let eval_time = if anim.paused { 0.0 } else { time };
    let timing = Timing {
        begins: vec![anim.delay],
        smil_intervals: Vec::new(),
        dur: anim.dur,
        indefinite: anim.indefinite,
        repeat_count: anim.repeat_count,
        fill_forwards: anim.fill_forwards,
        fill_backwards: anim.fill_backwards,
        cycle_period: None,
        periodic_begins: Vec::new(),
        restart_when_not_active: false,
    };
    timing
        .local_progress_directed(eval_time, anim.direction)
        .is_some()
}

fn element_has_active_transform_anim(
    el: Node<'_, '_>,
    css: &CssStyleInfo,
    time: f32,
) -> bool {
    if node_has_important_css_prop(el, "transform", css)
        || node_has_important_css_prop(el, "-webkit-transform", css)
    {
        return false;
    }
    let (bindings, _, _) = resolve_element_css(el, css);
    bindings.iter().any(|b| {
        css.keyframes.get(&b.name).is_some_and(|frames| {
            frames
                .iter()
                .any(|kf| kf.props.keys().any(|k| k.eq_ignore_ascii_case("transform")))
        }) && css_binding_active_at(b, time)
    })
}

enum FilteredSheetItem<'a> {
    RawAtStmt {
        name: String,
        prelude: &'a str,
    },
    RawAtBlock {
        name: String,
        prelude: &'a str,
        body: &'a str,
    },
    GroupAt {
        name: String,
        prelude: &'a str,
        children: Vec<FilteredSheetItem<'a>>,
    },
    Rule {
        header: String,
        decls: Vec<(String, &'a str)>,
        is_transform_animated: bool,
    },
}

fn collect_filtered_sheet_items<'a>(
    input: &'a str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    all_elements: &[Node<'_, '_>],
    css: &CssStyleInfo,
    time: f32,
) -> Vec<FilteredSheetItem<'a>> {
    let mut seen_non_ns = !allow_namespace;
    let mut out = Vec::new();

    for item in parse_stylesheet_items(input) {
        match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if keyframes_rule_name(&name, prelude).is_some() {
                    continue;
                }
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
                    } else if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
                out.push(FilteredSheetItem::RawAtStmt { name, prelude });
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(body),
            } => {
                seen_non_ns = true;
                if keyframes_rule_name(&name, prelude).is_some() {
                    continue;
                }
                if is_grouping_at_rule(&name) {
                    let children = collect_filtered_sheet_items(
                        body,
                        false,
                        namespaces,
                        all_elements,
                        css,
                        time,
                    );
                    if !children.is_empty() {
                        out.push(FilteredSheetItem::GroupAt {
                            name,
                            prelude,
                            children,
                        });
                    }
                } else {
                    out.push(FilteredSheetItem::RawAtBlock {
                        name,
                        prelude,
                        body,
                    });
                }
            }
            CssSheetItem::QualifiedRule {
                prelude: header,
                body,
            } => {
                seen_non_ns = true;
                let raw_decls = parse_css_decls(body);
                if raw_decls.is_empty() {
                    continue;
                }
                let ns_opt = (!namespaces.is_empty()).then_some(&*namespaces);
                let selector_all_targets_transform_animated = |sel: &str| -> bool {
                    let mut saw_match = false;
                    for &el in all_elements {
                        if selector_specificity_if_matches_ns(sel, el, ns_opt).is_some() {
                            saw_match = true;
                            if !element_has_active_transform_anim(el, css, time) {
                                return false;
                            }
                        }
                    }
                    saw_match
                };

                let mut animated_sels: Vec<&str> = Vec::new();
                let mut static_sels: Vec<&str> = Vec::new();
                for sel in split_css_selector_list(header) {
                    if selector_all_targets_transform_animated(sel) {
                        animated_sels.push(sel);
                    } else {
                        static_sels.push(sel);
                    }
                }
                let all_pairs: Vec<(String, &'a str)> = raw_decls
                    .iter()
                    .map(|d| (d.name.clone(), d.raw))
                    .collect();
                if animated_sels.is_empty() {
                    out.push(FilteredSheetItem::Rule {
                        header: header.to_owned(),
                        decls: all_pairs,
                        is_transform_animated: false,
                    });
                    continue;
                }
                let stripped_decls: Vec<(String, &'a str)> = raw_decls
                    .iter()
                    .filter(|d| {
                        d.important || (d.name != "transform" && d.name != "-webkit-transform")
                    })
                    .map(|d| (d.name.clone(), d.raw))
                    .collect();
                if static_sels.is_empty() {
                    out.push(FilteredSheetItem::Rule {
                        header: header.to_owned(),
                        decls: stripped_decls,
                        is_transform_animated: true,
                    });
                } else {
                    out.push(FilteredSheetItem::Rule {
                        header: static_sels.join(", "),
                        decls: all_pairs,
                        is_transform_animated: false,
                    });
                    if !stripped_decls.is_empty() {
                        out.push(FilteredSheetItem::Rule {
                            header: animated_sels.join(", "),
                            decls: stripped_decls,
                            is_transform_animated: true,
                        });
                    }
                }
            }
        }
    }
    out
}

fn filtered_items_have_static_transform(items: &[FilteredSheetItem<'_>]) -> bool {
    items.iter().any(|item| match item {
        FilteredSheetItem::Rule { decls, .. } => decls
            .iter()
            .any(|(p, _)| p == "transform" || p == "-webkit-transform"),
        FilteredSheetItem::GroupAt { children, .. } => {
            filtered_items_have_static_transform(children)
        }
        FilteredSheetItem::RawAtStmt { .. } | FilteredSheetItem::RawAtBlock { .. } => false,
    })
}

fn write_filtered_sheet_items(
    items: &[FilteredSheetItem<'_>],
    sheet_has_static_transform: bool,
    out: &mut String,
) {
    for item in items {
        match item {
            FilteredSheetItem::RawAtStmt { name, prelude } => {
                if prelude.is_empty() {
                    let _ = write!(out, "@{name};");
                } else {
                    let _ = write!(out, "@{name} {prelude};");
                }
            }
            FilteredSheetItem::RawAtBlock {
                name,
                prelude,
                body,
            } => {
                if prelude.is_empty() {
                    let _ = write!(out, "@{name}{{{body}}}");
                } else {
                    let _ = write!(out, "@{name} {prelude}{{{body}}}");
                }
            }
            FilteredSheetItem::GroupAt {
                name,
                prelude,
                children,
            } => {
                let mut inner = String::new();
                write_filtered_sheet_items(children, sheet_has_static_transform, &mut inner);
                if !inner.is_empty() {
                    if prelude.is_empty() {
                        let _ = write!(out, "@{name}{{{inner}}}");
                    } else {
                        let _ = write!(out, "@{name} {prelude}{{{inner}}}");
                    }
                }
            }
            FilteredSheetItem::Rule {
                header,
                decls,
                is_transform_animated,
            } => {
                let keep_origin = sheet_has_static_transform && !is_transform_animated;
                let kept: Vec<&str> = decls
                    .iter()
                    .filter(|(p, _)| keep_non_animation_prop(p, keep_origin))
                    .map(|(_, raw)| *raw)
                    .collect();
                if !kept.is_empty() {
                    let _ = write!(out, "{header}{{{}}}", kept.join(";"));
                }
            }
        }
    }
}

fn strip_animation_css(
    input: &str,
    doc: &Document<'_>,
    css: &CssStyleInfo,
    time: f32,
) -> String {
    let all_elements: Vec<Node<'_, '_>> = doc.descendants().filter(|n| n.is_element()).collect();
    let mut namespaces = CssNamespaces::default();
    let filtered = collect_filtered_sheet_items(input, true, &mut namespaces, &all_elements, css, time);
    let sheet_has_static_transform = filtered_items_have_static_transform(&filtered);
    let mut out = String::new();
    write_filtered_sheet_items(&filtered, sheet_has_static_transform, &mut out);
    out
}

fn strip_inline_animation_style(
    input: &str,
    attr_overrides: &HashMap<String, String>,
    transform_overridden: bool,
) -> String {
    let mut raw_decls: Vec<(String, &str)> = Vec::new();
    for decl in parse_css_decls(input) {
        if !decl.important {
            if transform_overridden
                && (decl.name == "transform" || decl.name == "-webkit-transform")
            {
                continue;
            }
            if attr_overrides
                .keys()
                .any(|ok| ok.eq_ignore_ascii_case(&decl.name))
            {
                continue;
            }
        }
        raw_decls.push((decl.name, decl.raw));
    }
    let has_static_transform = raw_decls
        .iter()
        .any(|(p, _)| p == "transform" || p == "-webkit-transform");
    raw_decls
        .into_iter()
        .filter(|(p, _)| keep_non_animation_prop(p, has_static_transform))
        .map(|(_, raw)| raw)
        .collect::<Vec<_>>()
        .join(";")
}

/// Drops CSS animation declarations and—when no static CSS `transform` remains—
/// `transform-origin`/`transform-box` declarations that have already been baked
/// into the SVG `transform` attribute (avoiding double-origin shifts in browsers).
fn keep_non_animation_prop(prop: &str, has_static_transform: bool) -> bool {
    if prop.starts_with("animation")
        || prop.starts_with("-webkit-animation")
        || prop.starts_with("-moz-animation")
    {
        return false;
    }
    if !has_static_transform
        && matches!(
            prop,
            "transform-origin" | "-webkit-transform-origin" | "transform-box"
        )
    {
        return false;
    }
    true
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    split_css_selector_list(input)
}

/// Returns the geometric-length-to-`pathLength` scale ratio for `node`, or `1.0` if absent.
pub(crate) fn path_length_scale_for_node(node: Node<'_, '_>, view_box: [f32; 4]) -> f32 {
    let Some(raw_pl) = node.attribute("pathLength") else {
        return 1.0;
    };
    let Ok(pl) = raw_pl.trim().parse::<f32>() else {
        return 1.0;
    };
    if !pl.is_finite() || pl <= 0.0 {
        return 1.0;
    }
    let empty: HashMap<String, String> = HashMap::new();
    match element_geometric_length(node, &empty, Some(view_box)) {
        Some(actual) if actual.is_finite() && actual > 0.0 => actual / pl,
        _ => 1.0,
    }
}

/// Result of lowering document-level SMIL and CSS animations to `VA01` tracks.
pub(crate) struct IrAnimLowering {
    pub header: vecanim_ir::IrAnimHeader,
    /// `Some(tracks)` when every animation in the document lowered losslessly to IR tracks;
    /// `None` when the compiler should fall back to `IrPayload::BakedFrames`.
    pub tracks: Option<Vec<vecanim_ir::IrTrack>>,
    /// Representative static pose time in integer milliseconds (`None` means authored base pose).
    pub static_pose_time_ms: Option<u32>,
}

/// Inspects an animated SVG and returns both its [`IrAnimHeader`] and sampled frames from a single
/// sampling pass (avoiding redundant frame sampling on `BakedFrames` fallbacks).
pub(crate) fn inspect_full_anim_header_and_frames(
    raw_svg: &str,
    static_svg: Option<&str>,
) -> Option<(vecanim_ir::IrAnimHeader, Vec<String>)> {
    let resolved = crate::svg::resolve_css_var_fallbacks(raw_svg);
    let doc = Document::parse_with_options(
        resolved.as_ref(),
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .ok()?;
    let css = parse_stylesheet(&doc);
    let schedule = collect_smil_schedule(&doc);
    let details = inspect_parsed(&doc, &css, &schedule)?;
    let anchor = compute_rest_anchor(&doc, static_svg, &css, &schedule, details.spec);
    let (frames, bleed_fraction) =
        sample_svg_frames_with_bleed(raw_svg, details.spec.frame_count, None);
    Some((
        vecanim_ir::IrAnimHeader {
            spec: details.spec,
            loop_steady_offset_ms: vecanim_ir::secs_to_ms_round(f64::from(details.loop_steady_offset)),
            rest_anchor: anchor,
            bleed_fraction,
        },
        frames,
    ))
}

fn compute_rest_anchor(
    doc: &Document<'_>,
    static_svg: Option<&str>,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
    spec: AnimationSpec,
) -> RestAnchor {
    if matches!(spec.mode, PlaybackMode::IntroLoop { .. }) {
        return RestAnchor::LoopPhase(0.35);
    }
    if spec.loops() {
        if needs_mid_cycle_static_pose(doc, css, schedule) {
            RestAnchor::LoopPhase(0.35)
        } else {
            RestAnchor::Start
        }
    } else if matches!(spec.mode, PlaybackMode::OneShot { .. }) {
        if is_draw_in_oneshot(doc, css, schedule) {
            RestAnchor::End
        } else {
            let static_doc = static_svg.and_then(|s| Document::parse(s).ok());
            if !has_displaced_freeze_end(doc, static_doc.as_ref(), css, schedule) {
                RestAnchor::End
            } else {
                RestAnchor::Start
            }
        }
    } else {
        RestAnchor::Start
    }
}

/// Returns every element `NodeId` bound to an active CSS `@keyframes` animation.
pub(crate) fn collect_css_animated_node_ids(doc: &Document<'_>) -> HashSet<NodeId> {
    let css = parse_stylesheet(doc);
    let mut out = HashSet::new();
    if css.keyframes.is_empty() {
        return out;
    }
    for elem in doc.descendants().filter(|n| n.is_element()) {
        let (bindings, _, _) = resolve_element_css(elem, &css);
        if bindings.iter().any(|b| css.keyframes.contains_key(&b.name)) {
            out.insert(elem.id());
        }
    }
    out
}

/// Lowers all SMIL and CSS animations in `doc` onto the lowered `IrScene` nodes.
pub(crate) fn lower_document_animations(
    doc: &Document<'_>,
    source_svg: &str,
    static_svg: Option<&str>,
    node_map: &HashMap<NodeId, u32>,
    nodes: &[vecanim_ir::IrNode],
    node_vis_flags: &HashMap<NodeId, (bool, bool)>,
    base_view_box: [f32; 4],
) -> Option<IrAnimLowering> {
    let css = parse_stylesheet(doc);
    let schedule = collect_smil_schedule(doc);
    let details = inspect_parsed(doc, &css, &schedule)?;
    let anchor = compute_rest_anchor(doc, static_svg, &css, &schedule, details.spec);
    let duration_secs = (details.spec.duration_ms() / 1000.0).max(0.05);
    let static_pose_time_ms = match (details.spec.mode, anchor) {
        (
            PlaybackMode::IntroLoop {
                intro_ms, loop_ms, ..
            },
            RestAnchor::LoopPhase(phase),
        ) => {
            let intro_secs = (f64::from(intro_ms) / 1000.0).max(0.05);
            let loop_secs = (f64::from(loop_ms) / 1000.0).max(0.05);
            let t = f64::from(details.loop_steady_offset).max(intro_secs)
                + f64::from(phase) * loop_secs;
            Some(vecanim_ir::secs_to_ms_round(t))
        }
        (_, RestAnchor::End) => Some(vecanim_ir::secs_to_ms_round(f64::from(duration_secs))),
        (_, RestAnchor::LoopPhase(phase)) => Some(vecanim_ir::secs_to_ms_round(
            f64::from(details.loop_steady_offset) + f64::from(phase) * f64::from(duration_secs),
        )),
        (_, RestAnchor::Start) => None,
    };

    // Try vector track lowering BEFORE sampling frames for bleed so BakedFrames fallbacks do not
    // waste a full frame-sampling pass here.
    let tracks = try_lower_all_tracks(
        doc,
        &css,
        &schedule,
        node_map,
        nodes,
        node_vis_flags,
        base_view_box,
    );
    tracks.as_ref()?;

    let (_, bleed_fraction) =
        sample_svg_frames_with_bleed(source_svg, details.spec.frame_count, None);
    let header = vecanim_ir::IrAnimHeader {
        spec: details.spec,
        loop_steady_offset_ms: vecanim_ir::secs_to_ms_round(f64::from(details.loop_steady_offset)),
        rest_anchor: anchor,
        bleed_fraction,
    };

    Some(IrAnimLowering {
        header,
        tracks,
        static_pose_time_ms,
    })
}

fn css_easing_to_ir(e: CssEasing) -> vecanim_ir::IrSegEasing {
    match e {
        CssEasing::CubicBezier(x1, y1, x2, y2) => {
            if (x1 - 0.0).abs() <= 1e-6
                && (y1 - 0.0).abs() <= 1e-6
                && (x2 - 1.0).abs() <= 1e-6
                && (y2 - 1.0).abs() <= 1e-6
            {
                vecanim_ir::IrSegEasing::Linear
            } else {
                vecanim_ir::IrSegEasing::CubicBezier([x1, y1, x2, y2])
            }
        }
        CssEasing::Steps { count, position } => vecanim_ir::IrSegEasing::Steps(
            count,
            match position {
                StepPosition::JumpStart => vecanim_ir::IrStepPos::JumpStart,
                StepPosition::JumpEnd => vecanim_ir::IrStepPos::JumpEnd,
                StepPosition::JumpBoth => vecanim_ir::IrStepPos::JumpBoth,
                StepPosition::JumpNone => vecanim_ir::IrStepPos::JumpNone,
            },
        ),
    }
}

fn css_dir_to_ir(d: CssDirection) -> vecanim_ir::IrDirection {
    match d {
        CssDirection::Normal => vecanim_ir::IrDirection::Normal,
        CssDirection::Reverse => vecanim_ir::IrDirection::Reverse,
        CssDirection::Alternate => vecanim_ir::IrDirection::Alternate,
        CssDirection::AlternateReverse => vecanim_ir::IrDirection::AlternateReverse,
    }
}

fn gcd_usize(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

fn lcm_usize(a: usize, b: usize) -> usize {
    if a == 0 || b == 0 {
        0
    } else {
        (a / gcd_usize(a, b)).saturating_mul(b)
    }
}

fn parse_dash_list_ir(raw: &str, scale: f32) -> Option<Vec<f32>> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for tok in trimmed.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        let v = parse_css_abs_length_px(tok)?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        out.push(v * scale);
    }
    Some(out)
}

fn normalize_dash_keyframes(values: &mut [vecanim_ir::IrTrackValue]) -> bool {
    let mut target_len = 0usize;
    for v in values.iter() {
        let vecanim_ir::IrTrackValue::FloatList(list) = v else {
            return false;
        };
        if !list.is_empty() {
            target_len = if target_len == 0 {
                list.len()
            } else {
                lcm_usize(target_len, list.len())
            };
        }
    }
    if target_len > 64 {
        return false;
    }
    if target_len == 0 {
        return true;
    }
    for v in values.iter_mut() {
        if let vecanim_ir::IrTrackValue::FloatList(list) = v {
            if list.is_empty() {
                return false;
            }
            if list.len() != target_len {
                let orig = list.clone();
                list.clear();
                for i in 0..target_len {
                    list.push(orig[i % orig.len()]);
                }
            }
        }
    }
    true
}

fn parse_scalar_for_attr(attr: &str, raw: &str, scale: f32) -> Option<f32> {
    let trimmed = raw.trim();
    match attr {
        "opacity" | "fill-opacity" | "stroke-opacity" => {
            if let Some(pct) = trimmed.strip_suffix('%') {
                let v = pct.trim().parse::<f32>().ok()?;
                v.is_finite().then_some((v / 100.0).clamp(0.0, 1.0))
            } else {
                let v = trimmed.parse::<f32>().ok()?;
                v.is_finite().then_some(v.clamp(0.0, 1.0))
            }
        }
        _ => parse_css_abs_length_px(trimmed).map(|v| v * scale),
    }
}

fn attr_to_ir_channel_and_val(
    attr: &str,
    raw: &str,
    target_node: Option<&vecanim_ir::IrNode>,
    dash_scale: f32,
) -> Option<(vecanim_ir::IrChannel, vecanim_ir::IrTrackValue)> {
    use vecanim_ir::{IrChannel, IrGeom, IrNode, IrTrackValue};
    match attr {
        "viewBox" | "viewbox" => {
            if target_node.is_some() {
                return None;
            }
            let parts: Vec<f32> = raw
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<f32>().ok())
                .collect::<Option<Vec<_>>>()?;
            if parts.len() == 4 && parts.iter().all(|v| v.is_finite()) {
                Some((
                    IrChannel::ViewBox,
                    IrTrackValue::Vec4([parts[0], parts[1], parts[2], parts[3]]),
                ))
            } else {
                None
            }
        }
        "opacity" => {
            target_node?;
            Some((
                IrChannel::Opacity,
                IrTrackValue::Scalar(parse_scalar_for_attr(attr, raw, 1.0)?),
            ))
        }
        "visibility" => {
            // `visibility` is inherited in SVG (children may override with `visibility="visible"`),
            // whereas `IrGroup.visible = false` skips the whole group (matching `display="none"`).
            // Allow `visibility` tracks on leaf shapes; fall back for groups.
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            let vis = if raw.trim().eq_ignore_ascii_case("hidden")
                || raw.trim().eq_ignore_ascii_case("collapse")
            {
                0.0
            } else {
                1.0
            };
            Some((IrChannel::Visibility, IrTrackValue::Scalar(vis)))
        }
        "display" => {
            target_node?;
            let vis = if raw.trim().eq_ignore_ascii_case("none") {
                0.0
            } else {
                1.0
            };
            Some((IrChannel::Visibility, IrTrackValue::Scalar(vis)))
        }
        "fill-opacity" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::FillOpacity,
                IrTrackValue::Scalar(parse_scalar_for_attr(attr, raw, 1.0)?),
            ))
        }
        "stroke-opacity" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::StrokeOpacity,
                IrTrackValue::Scalar(parse_scalar_for_attr(attr, raw, 1.0)?),
            ))
        }
        "stroke-dashoffset" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::StrokeDashoffset,
                IrTrackValue::Scalar(parse_scalar_for_attr(attr, raw, dash_scale)?),
            ))
        }
        "stroke-width" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::StrokeWidth,
                IrTrackValue::Scalar(parse_scalar_for_attr(attr, raw, 1.0)?),
            ))
        }
        "stroke-dasharray" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::StrokeDasharray,
                IrTrackValue::FloatList(parse_dash_list_ir(raw, dash_scale)?),
            ))
        }
        "fill" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::FillColor,
                IrTrackValue::Color(crate::svg_lower::parse_ir_solid_color(raw)?),
            ))
        }
        "stroke" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::StrokeColor,
                IrTrackValue::Color(crate::svg_lower::parse_ir_solid_color(raw)?),
            ))
        }
        "d" => {
            let IrNode::Shape(_) = target_node? else {
                return None;
            };
            Some((
                IrChannel::PathMorph,
                IrTrackValue::PathCmds(crate::svg_lower::parse_ir_path_cmds(raw)?),
            ))
        }
        "x" | "y" | "width" | "height" | "rx" | "ry" | "cx" | "cy" | "r" | "x1" | "y1" | "x2"
        | "y2" => {
            let IrNode::Shape(shape) = target_node? else {
                return None;
            };
            let v = parse_scalar_for_attr(attr, raw, 1.0)?;
            let ch = match (&shape.geom, attr) {
                (IrGeom::Rect { .. }, "x") => IrChannel::RectX,
                (IrGeom::Rect { .. }, "y") => IrChannel::RectY,
                (IrGeom::Rect { .. }, "width") => IrChannel::RectW,
                (IrGeom::Rect { .. }, "height") => IrChannel::RectH,
                (IrGeom::Rect { .. }, "rx") => IrChannel::RectRx,
                (IrGeom::Rect { .. }, "ry") => IrChannel::RectRy,
                (IrGeom::Circle { .. }, "cx") => IrChannel::CircleCx,
                (IrGeom::Circle { .. }, "cy") => IrChannel::CircleCy,
                (IrGeom::Circle { .. }, "r") => IrChannel::CircleR,
                (IrGeom::Ellipse { .. }, "cx") => IrChannel::EllipseCx,
                (IrGeom::Ellipse { .. }, "cy") => IrChannel::EllipseCy,
                (IrGeom::Ellipse { .. }, "rx") => IrChannel::EllipseRx,
                (IrGeom::Ellipse { .. }, "ry") => IrChannel::EllipseRy,
                (IrGeom::Line { .. }, "x1") => IrChannel::LineX1,
                (IrGeom::Line { .. }, "y1") => IrChannel::LineY1,
                (IrGeom::Line { .. }, "x2") => IrChannel::LineX2,
                (IrGeom::Line { .. }, "y2") => IrChannel::LineY2,
                _ => return None,
            };
            Some((ch, IrTrackValue::Scalar(v)))
        }
        _ => None,
    }
}

fn base_value_for_attr(
    attr: &str,
    node: &vecanim_ir::IrNode,
) -> Option<vecanim_ir::IrTrackValue> {
    use vecanim_ir::{IrGeom, IrNode, IrPaint, IrTrackValue};
    match (attr, node) {
        ("opacity", IrNode::Group(g)) => Some(IrTrackValue::Scalar(g.opacity)),
        ("opacity", IrNode::Shape(s)) => Some(IrTrackValue::Scalar(s.opacity)),
        ("visibility" | "display", IrNode::Group(g)) => {
            Some(IrTrackValue::Scalar(if g.visible { 1.0 } else { 0.0 }))
        }
        ("visibility" | "display", IrNode::Shape(s)) => {
            Some(IrTrackValue::Scalar(if s.visible { 1.0 } else { 0.0 }))
        }
        ("fill-opacity", IrNode::Shape(s)) => Some(IrTrackValue::Scalar(s.fill_opacity)),
        ("stroke-opacity", IrNode::Shape(s)) => Some(IrTrackValue::Scalar(s.stroke_opacity)),
        ("stroke-dashoffset", IrNode::Shape(s)) => Some(IrTrackValue::Scalar(s.stroke_dashoffset)),
        ("stroke-width", IrNode::Shape(s)) => Some(IrTrackValue::Scalar(s.stroke_width)),
        ("stroke-dasharray", IrNode::Shape(s)) => {
            Some(IrTrackValue::FloatList(s.stroke_dasharray.clone()))
        }
        ("fill", IrNode::Shape(s)) => match s.fill {
            IrPaint::Solid(c) => Some(IrTrackValue::Color(c)),
            _ => None,
        },
        ("stroke", IrNode::Shape(s)) => match s.stroke {
            IrPaint::Solid(c) => Some(IrTrackValue::Color(c)),
            _ => None,
        },
        ("d", IrNode::Shape(s)) => match &s.geom {
            IrGeom::Path(cmds) => Some(IrTrackValue::PathCmds(cmds.clone())),
            _ => None,
        },
        (a, IrNode::Shape(s)) => match (&s.geom, a) {
            (IrGeom::Rect { x, .. }, "x") => Some(IrTrackValue::Scalar(*x)),
            (IrGeom::Rect { y, .. }, "y") => Some(IrTrackValue::Scalar(*y)),
            (IrGeom::Rect { w, .. }, "width") => Some(IrTrackValue::Scalar(*w)),
            (IrGeom::Rect { h, .. }, "height") => Some(IrTrackValue::Scalar(*h)),
            (IrGeom::Rect { rx, .. }, "rx") => Some(IrTrackValue::Scalar(*rx)),
            (IrGeom::Rect { ry, .. }, "ry") => Some(IrTrackValue::Scalar(*ry)),
            (IrGeom::Circle { cx, .. }, "cx") => Some(IrTrackValue::Scalar(*cx)),
            (IrGeom::Circle { cy, .. }, "cy") => Some(IrTrackValue::Scalar(*cy)),
            (IrGeom::Circle { r, .. }, "r") => Some(IrTrackValue::Scalar(*r)),
            (IrGeom::Ellipse { cx, .. }, "cx") => Some(IrTrackValue::Scalar(*cx)),
            (IrGeom::Ellipse { cy, .. }, "cy") => Some(IrTrackValue::Scalar(*cy)),
            (IrGeom::Ellipse { rx, .. }, "rx") => Some(IrTrackValue::Scalar(*rx)),
            (IrGeom::Ellipse { ry, .. }, "ry") => Some(IrTrackValue::Scalar(*ry)),
            (IrGeom::Line { x1, .. }, "x1") => Some(IrTrackValue::Scalar(*x1)),
            (IrGeom::Line { y1, .. }, "y1") => Some(IrTrackValue::Scalar(*y1)),
            (IrGeom::Line { x2, .. }, "x2") => Some(IrTrackValue::Scalar(*x2)),
            (IrGeom::Line { y2, .. }, "y2") => Some(IrTrackValue::Scalar(*y2)),
            _ => None,
        },
        _ => None,
    }
}

fn path_cmds_tags_match(a: &[vecanim_ir::IrPathCmd], b: &[vecanim_ir::IrPathCmd]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| std::mem::discriminant(x) == std::mem::discriminant(y))
}

fn parse_smil_transform_value(
    kind: &str,
    raw: &str,
    origin: [f32; 2],
) -> Option<(vecanim_ir::IrTransformOp, vecanim_ir::IrTrackValue)> {
    use vecanim_ir::{IrTrackValue, IrTransformOp};
    let nums: Vec<f32> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.is_empty() || !nums.iter().all(|v| v.is_finite()) {
        return None;
    }
    match kind {
        "translate" => {
            let tx = nums[0];
            let ty = nums.get(1).copied().unwrap_or(0.0);
            Some((IrTransformOp::Translate, IrTrackValue::Vec2([tx, ty])))
        }
        "scale" => {
            let sx = nums[0];
            let sy = nums.get(1).copied().unwrap_or(sx);
            Some((IrTransformOp::Scale, IrTrackValue::Vec2([sx, sy])))
        }
        "rotate" => {
            let deg = nums[0];
            if nums.len() >= 3 {
                Some((
                    IrTransformOp::Rotate,
                    IrTrackValue::Vec3([deg, nums[1] + origin[0], nums[2] + origin[1]]),
                ))
            } else {
                Some((IrTransformOp::Rotate, IrTrackValue::Scalar(deg)))
            }
        }
        "skewX" | "skewx" => Some((IrTransformOp::SkewX, IrTrackValue::Scalar(nums[0]))),
        "skewY" | "skewy" => Some((IrTransformOp::SkewY, IrTrackValue::Scalar(nums[0]))),
        _ => None,
    }
}

fn changes_path_length(ch: vecanim_ir::IrChannel) -> bool {
    use vecanim_ir::IrChannel;
    matches!(
        ch,
        IrChannel::PathMorph
            | IrChannel::RectW
            | IrChannel::RectH
            | IrChannel::RectRx
            | IrChannel::RectRy
            | IrChannel::CircleR
            | IrChannel::EllipseRx
            | IrChannel::EllipseRy
            | IrChannel::LineX1
            | IrChannel::LineY1
            | IrChannel::LineX2
            | IrChannel::LineY2
    )
}

fn has_visibility_display_conflict(
    attr: &str,
    node_id: NodeId,
    target_ir_idx: u32,
    node_vis_flags: &HashMap<NodeId, (bool, bool)>,
    seen_vis_attr: &mut HashMap<u32, &'static str>,
) -> bool {
    let key: &'static str = if attr.eq_ignore_ascii_case("display") {
        "display"
    } else if attr.eq_ignore_ascii_case("visibility") {
        "visibility"
    } else {
        return false;
    };
    if let Some(&(vis_hidden, display_none)) = node_vis_flags.get(&node_id)
        && ((key == "display" && vis_hidden) || (key == "visibility" && display_none))
    {
        return true;
    }
    if let Some(&prev) = seen_vis_attr.get(&target_ir_idx) {
        if prev != key {
            return true;
        }
    } else {
        seen_vis_attr.insert(target_ir_idx, key);
    }
    false
}

fn try_lower_all_tracks(
    doc: &Document<'_>,
    css: &CssStyleInfo,
    schedule: &SmilSchedule,
    node_map: &HashMap<NodeId, u32>,
    nodes: &[vecanim_ir::IrNode],
    node_vis_flags: &HashMap<NodeId, (bool, bool)>,
    base_view_box: [f32; 4],
) -> Option<Vec<vecanim_ir::IrTrack>> {
    use vecanim_ir::{
        IDENTITY_TRANSFORM, IrChannel, IrDirection, IrKeyframe, IrNode, IrSegEasing, IrTrack,
        IrTrackTiming, IrTrackValue, IrTransformOp,
    };

    let root = doc.root_element();
    let mut out_tracks: Vec<IrTrack> = Vec::new();
    let empty_overrides: HashMap<String, String> = HashMap::new();
    let mut geom_animated_nodes: HashSet<NodeId> = HashSet::new();
    let mut transform_animated_nodes: HashSet<NodeId> = HashSet::new();
    let mut dynamic_ref_box_nodes: Vec<(NodeId, CssTransformBox)> = Vec::new();
    let mut smil_viewbox_origin_rel = false;
    let mut has_root_viewbox_anim = false;
    let mut seen_vis_attr: HashMap<u32, &'static str> = HashMap::new();

    // 1. Lower SMIL tracks (`<animate>`, `<animateTransform>`, `<set>`).
    let smil_targets = collect_smil_targets(doc);
    let mut sorted_targets: Vec<(NodeId, Vec<(usize, Node<'_, '_>)>)> =
        smil_targets.into_iter().collect();
    sorted_targets.sort_by_key(|(_, anims)| anims.iter().map(|(o, _)| *o).min().unwrap_or(0));

    for (target_id, mut anims) in sorted_targets {
        anims.sort_by_key(|(order, _)| *order);
        let target_elem = doc.get_node(target_id)?;
        let (target_ir_idx, target_ir_node) = if target_id == root.id() {
            (u32::MAX, None)
        } else {
            let &idx = node_map.get(&target_id)?;
            (idx, nodes.get(idx as usize))
        };
        let mut seen_smil_slots: HashMap<u8, (bool, Option<(u32, u32, u32, bool)>)> = HashMap::new();

        // Compute pathLength scale if target has `pathLength`.
        let dash_scale = if let Some(raw_pl) = target_elem.attribute("pathLength") {
            let pl: f32 = raw_pl.trim().parse().ok()?;
            if pl.is_finite() && pl > 0.0 {
                let actual = element_geometric_length(
                    target_elem,
                    &empty_overrides,
                    Some(base_view_box),
                )?;
                actual / pl
            } else {
                1.0
            }
        } else {
            1.0
        };

        for (_, anim_node) in anims {
            if anim_node.tag_name().name() == "discard" {
                return None;
            }
            let Some(track) = parse_smil_track(anim_node, schedule) else {
                continue;
            };
            // `<animateMotion>`, `accumulate="sum"`, or multi-period syncbase schedules fall back to BakedFrames.
            if track.motion_path.is_some() || track.accumulate_sum {
                return None;
            }
            if track.timing.periodic_begins.len() > 1 {
                let first_p = track.timing.periodic_begins[0].1;
                if track.timing.periodic_begins.iter().any(|&(_, p)| p != first_p) {
                    return None;
                }
            }
            if track.values.is_empty() {
                continue;
            }
            // If SMIL `<animate>` uses `by="..."` (or `to` without `from`), parse_smil_track may
            // have emitted a single value for `<set>` or an empty/implicit start; require >= 1 value.
            let is_set = anim_node.tag_name().name() == "set";
            if !is_set && anim_node.attribute("by").is_some() {
                return None;
            }
            let is_to_only = !is_set
                && ((track.values.len() == 1)
                    || (track.values.len() == 2 && track.values[0].is_empty()))
                && anim_node.attribute("to").is_some()
                && anim_node.attribute("values").is_none()
                && anim_node.attribute("from").is_none();
            let parsed_value_slice: &[String] = if is_to_only && track.values.len() == 2 {
                &track.values[1..]
            } else {
                &track.values
            };
            if track.timing.smil_intervals.is_empty() {
                continue;
            }
            // Reject overlapping or truncated-repeat multi-interval SMIL that cannot be represented
            // cleanly as independent `IrTrackTiming` entries.
            if track.timing.smil_intervals.len() > 1 && track.timing.cycle_period.is_some() {
                return None;
            }

            let mut raw_vals: Vec<IrTrackValue> = Vec::with_capacity(track.values.len());
            let channel = if let Some(ref tf_type) = track.transform_type {
                target_ir_node?;
                let (_, css_origin_opt, css_tbox) = resolve_element_css(target_elem, css);
                let eff_origin = css_origin_opt
                    .or_else(|| target_elem.attribute("transform-origin").map(str::to_owned));
                let non_viewbox = matches!(
                    css_tbox,
                    CssTransformBox::FillBox | CssTransformBox::StrokeBox
                );
                if non_viewbox {
                    dynamic_ref_box_nodes.push((target_id, css_tbox));
                }
                if matches!(css_tbox, CssTransformBox::ViewBox)
                    && eff_origin.as_deref().is_some_and(origin_depends_on_viewbox)
                {
                    smil_viewbox_origin_rel = true;
                }
                let origin = if eff_origin.is_some() || non_viewbox {
                    let (ox, oy) = resolve_transform_origin(
                        eff_origin.as_deref(),
                        css_tbox,
                        target_elem,
                        css,
                        base_view_box,
                        &empty_overrides,
                        None,
                    );
                    [ox, oy]
                } else {
                    [0.0, 0.0]
                };
                let mut op_opt = None;
                for v in parsed_value_slice {
                    let (op, tv) = parse_smil_transform_value(tf_type, v, origin)?;
                    op_opt = Some(op);
                    raw_vals.push(tv);
                }
                let op = op_opt?;
                if is_to_only && track.calc_mode != CalcMode::Discrete {
                    let base_tf = match target_ir_node? {
                        IrNode::Group(g) => g.transform,
                        IrNode::Shape(s) => s.transform,
                    };
                    if base_tf != IDENTITY_TRANSFORM || track.additive_sum {
                        return None;
                    }
                    let base_tv = match op {
                        IrTransformOp::Translate => IrTrackValue::Vec2([0.0, 0.0]),
                        IrTransformOp::Rotate => IrTrackValue::Scalar(0.0),
                        IrTransformOp::Scale => IrTrackValue::Vec2([1.0, 1.0]),
                        IrTransformOp::SkewX | IrTransformOp::SkewY => IrTrackValue::Scalar(0.0),
                        IrTransformOp::Matrix => return None,
                    };
                    raw_vals.insert(0, base_tv);
                }
                IrChannel::Transform {
                    op,
                    origin,
                    additive: track.additive_sum,
                }
            } else {
                if track.additive_sum {
                    return None;
                }
                let mut ch_opt = None;
                for v in parsed_value_slice {
                    let (ch, tv) =
                        attr_to_ir_channel_and_val(&track.attr, v, target_ir_node, dash_scale)?;
                    ch_opt = Some(ch);
                    raw_vals.push(tv);
                }
                let ch = ch_opt?;
                if is_to_only && track.calc_mode != CalcMode::Discrete {
                    let base_tv = match (ch, target_ir_node) {
                        (IrChannel::Opacity, Some(IrNode::Group(g))) => {
                            IrTrackValue::Scalar(g.opacity)
                        }
                        (IrChannel::Opacity, Some(IrNode::Shape(s))) => {
                            IrTrackValue::Scalar(s.opacity)
                        }
                        (IrChannel::FillOpacity, Some(IrNode::Shape(s))) => {
                            IrTrackValue::Scalar(s.fill_opacity)
                        }
                        (IrChannel::StrokeOpacity, Some(IrNode::Shape(s))) => {
                            IrTrackValue::Scalar(s.stroke_opacity)
                        }
                        (IrChannel::StrokeDashoffset, Some(IrNode::Shape(s))) => {
                            IrTrackValue::Scalar(s.stroke_dashoffset)
                        }
                        (IrChannel::StrokeWidth, Some(IrNode::Shape(s))) => {
                            IrTrackValue::Scalar(s.stroke_width)
                        }
                        (IrChannel::StrokeDasharray, Some(IrNode::Shape(s))) => {
                            IrTrackValue::FloatList(s.stroke_dasharray.clone())
                        }
                        (IrChannel::FillColor, Some(IrNode::Shape(s))) => match s.fill {
                            vecanim_ir::IrPaint::Solid(c) => IrTrackValue::Color(c),
                            _ => return None,
                        },
                        (IrChannel::StrokeColor, Some(IrNode::Shape(s))) => match s.stroke {
                            vecanim_ir::IrPaint::Solid(c) => IrTrackValue::Color(c),
                            _ => return None,
                        },
                        (IrChannel::PathMorph, Some(IrNode::Shape(s))) => match &s.geom {
                            vecanim_ir::IrGeom::Path(cmds) => IrTrackValue::PathCmds(cmds.clone()),
                            _ => return None,
                        },
                        (IrChannel::RectX, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { x, .. } => IrTrackValue::Scalar(x),
                            _ => return None,
                        },
                        (IrChannel::RectY, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { y, .. } => IrTrackValue::Scalar(y),
                            _ => return None,
                        },
                        (IrChannel::RectW, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { w, .. } => IrTrackValue::Scalar(w),
                            _ => return None,
                        },
                        (IrChannel::RectH, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { h, .. } => IrTrackValue::Scalar(h),
                            _ => return None,
                        },
                        (IrChannel::RectRx, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { rx, .. } => IrTrackValue::Scalar(rx),
                            _ => return None,
                        },
                        (IrChannel::RectRy, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Rect { ry, .. } => IrTrackValue::Scalar(ry),
                            _ => return None,
                        },
                        (IrChannel::CircleCx, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Circle { cx, .. } => IrTrackValue::Scalar(cx),
                            _ => return None,
                        },
                        (IrChannel::CircleCy, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Circle { cy, .. } => IrTrackValue::Scalar(cy),
                            _ => return None,
                        },
                        (IrChannel::CircleR, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Circle { r, .. } => IrTrackValue::Scalar(r),
                            _ => return None,
                        },
                        (IrChannel::EllipseCx, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Ellipse { cx, .. } => IrTrackValue::Scalar(cx),
                            _ => return None,
                        },
                        (IrChannel::EllipseCy, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Ellipse { cy, .. } => IrTrackValue::Scalar(cy),
                            _ => return None,
                        },
                        (IrChannel::EllipseRx, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Ellipse { rx, .. } => IrTrackValue::Scalar(rx),
                            _ => return None,
                        },
                        (IrChannel::EllipseRy, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Ellipse { ry, .. } => IrTrackValue::Scalar(ry),
                            _ => return None,
                        },
                        (IrChannel::LineX1, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Line { x1, .. } => IrTrackValue::Scalar(x1),
                            _ => return None,
                        },
                        (IrChannel::LineY1, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Line { y1, .. } => IrTrackValue::Scalar(y1),
                            _ => return None,
                        },
                        (IrChannel::LineX2, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Line { x2, .. } => IrTrackValue::Scalar(x2),
                            _ => return None,
                        },
                        (IrChannel::LineY2, Some(IrNode::Shape(s))) => match s.geom {
                            vecanim_ir::IrGeom::Line { y2, .. } => IrTrackValue::Scalar(y2),
                            _ => return None,
                        },
                        (IrChannel::ViewBox, None) => IrTrackValue::Vec4(base_view_box),
                        _ => return None,
                    };
                    raw_vals.insert(0, base_tv);
                }
                if matches!(ch, IrChannel::Visibility)
                    && has_visibility_display_conflict(
                        &track.attr,
                        target_id,
                        target_ir_idx,
                        node_vis_flags,
                        &mut seen_vis_attr,
                    )
                {
                    return None;
                }
                if target_elem.attribute("pathLength").is_some() && changes_path_length(ch) {
                    return None;
                }
                // Single-axis `<rect rx>` / `<rect ry>` animation mirrors the omitted sibling
                // axis in SVG; fall back to BakedFrames unless the sibling attribute is explicit.
                if matches!(ch, IrChannel::RectRx) && target_elem.attribute("ry").is_none() {
                    return None;
                }
                if matches!(ch, IrChannel::RectRy) && target_elem.attribute("rx").is_none() {
                    return None;
                }
                if matches!(ch, IrChannel::StrokeDasharray) && !normalize_dash_keyframes(&mut raw_vals)
                {
                    return None;
                }
                if matches!(ch, IrChannel::PathMorph) {
                    let first = match raw_vals.first() {
                        Some(IrTrackValue::PathCmds(c)) => c,
                        _ => return None,
                    };
                    for v in &raw_vals[1..] {
                        let IrTrackValue::PathCmds(c) = v else {
                            return None;
                        };
                        if !path_cmds_tags_match(first, c) {
                            return None;
                        }
                    }
                }
                ch
            };

            let slot_key: u8 = match channel {
                IrChannel::Opacity => 0,
                IrChannel::FillOpacity => 1,
                IrChannel::StrokeOpacity => 2,
                IrChannel::StrokeDashoffset => 3,
                IrChannel::StrokeWidth => 4,
                IrChannel::Visibility => 5,
                IrChannel::StrokeDasharray => 6,
                IrChannel::FillColor => 7,
                IrChannel::StrokeColor => 8,
                IrChannel::Transform { .. } => 9,
                IrChannel::PathMorph => 10,
                IrChannel::RectX => 11,
                IrChannel::RectY => 12,
                IrChannel::RectW => 13,
                IrChannel::RectH => 14,
                IrChannel::RectRx => 15,
                IrChannel::RectRy => 16,
                IrChannel::CircleCx => 17,
                IrChannel::CircleCy => 18,
                IrChannel::CircleR => 19,
                IrChannel::EllipseCx => 20,
                IrChannel::EllipseCy => 21,
                IrChannel::EllipseRx => 22,
                IrChannel::EllipseRy => 23,
                IrChannel::LineX1 => 24,
                IrChannel::LineY1 => 25,
                IrChannel::LineX2 => 26,
                IrChannel::LineY2 => 27,
                IrChannel::ViewBox => 28,
            };
            if matches!(channel, IrChannel::ViewBox) {
                if has_percent_viewport_dependent_attr(doc) {
                    return None;
                }
                has_root_viewbox_anim = true;
            }
            if matches!(channel, IrChannel::Transform { .. }) {
                transform_animated_nodes.insert(target_id);
            }
            if track.attr.eq_ignore_ascii_case("display")
                || matches!(
                    channel,
                    IrChannel::StrokeWidth
                        | IrChannel::PathMorph
                        | IrChannel::RectX
                        | IrChannel::RectY
                        | IrChannel::RectW
                        | IrChannel::RectH
                        | IrChannel::RectRx
                        | IrChannel::RectRy
                        | IrChannel::CircleCx
                        | IrChannel::CircleCy
                        | IrChannel::CircleR
                        | IrChannel::EllipseCx
                        | IrChannel::EllipseCy
                        | IrChannel::EllipseRx
                        | IrChannel::EllipseRy
                        | IrChannel::LineX1
                        | IrChannel::LineY1
                        | IrChannel::LineX2
                        | IrChannel::LineY2
                )
            {
                geom_animated_nodes.insert(target_id);
            }
            let is_additive_tf = matches!(channel, IrChannel::Transform { additive: true, .. });
            let timing_sig = track.timing.smil_intervals.first().map(|iv| {
                let dur_bits = iv.simple_dur.as_secs_f32().to_bits();
                let active_bits = iv.active_dur.as_secs_f32().to_bits();
                (
                    iv.begin.as_secs_f32().to_bits(),
                    dur_bits,
                    active_bits,
                    track.timing.fill_forwards,
                )
            });
            if let Some(&(prev_additive, prev_sig)) = seen_smil_slots.get(&slot_key) {
                // Multiple SMIL tracks on the same property or competing transforms need SMIL
                // sandwich/activity-state arbitration unless both are additive transforms with
                // identical active & freeze windows.
                if !(is_additive_tf
                    && prev_additive
                    && track.timing.smil_intervals.len() == 1
                    && prev_sig == timing_sig)
                {
                    return None;
                }
            } else {
                seen_smil_slots.insert(
                    slot_key,
                    (
                        is_additive_tf && track.timing.smil_intervals.len() == 1,
                        timing_sig,
                    ),
                );
            }

            let n_vals = raw_vals.len();
            let is_hold_first =
                is_set || track.timing.smil_intervals.iter().any(|iv| iv.simple_dur.is_indefinite());
            // Store normalized `(offset, easing, val)` in `f64`, then quantize per interval's `dur_ms`.
            let mut norm_kfs: Vec<(f64, IrSegEasing, IrTrackValue)> = Vec::with_capacity(n_vals.max(2));
            if is_hold_first || n_vals == 1 {
                let v = raw_vals.into_iter().next()?;
                norm_kfs.push((0.0, IrSegEasing::Discrete, v.clone()));
                norm_kfs.push((1.0, IrSegEasing::Discrete, v));
            } else {
                let force_discrete = matches!(channel, IrChannel::Visibility)
                    || track.calc_mode == CalcMode::Discrete;
                let is_rotate = matches!(
                    channel,
                    IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        ..
                    }
                );
                let paced_times = if track.calc_mode == CalcMode::Paced && !force_discrete {
                    Some(compute_paced_key_times_ir(&raw_vals, is_rotate)?)
                } else {
                    None
                };
                for (i, val) in raw_vals.into_iter().enumerate() {
                    let offset: f64 = if let Some(ref pt) = paced_times {
                        f64::from(pt[i])
                    } else if track.key_times.len() == n_vals {
                        track.key_times[i]
                    } else if force_discrete {
                        i as f64 / n_vals as f64
                    } else {
                        i as f64 / (n_vals - 1) as f64
                    };
                    let easing = if force_discrete {
                        IrSegEasing::Discrete
                    } else if track.calc_mode == CalcMode::Spline && i < track.key_splines.len() {
                        IrSegEasing::CubicBezier(track.key_splines[i])
                    } else {
                        IrSegEasing::Linear
                    };
                    norm_kfs.push((offset, easing, val));
                }
            }

            let n_iv = track.timing.smil_intervals.len();
            if n_iv > 1 && track.timing.fill_forwards && is_additive_tf {
                // Freezing earlier intervals of an additive transform across gaps would double-add
                // when later intervals activate; fall back to BakedFrames.
                return None;
            }
            for (iv_idx, iv) in track.timing.smil_intervals.iter().enumerate() {
                if iv.strict_after.is_some() {
                    return None;
                }
                let begin_s = iv.begin.as_secs_f64();
                let dur_s = if is_hold_first {
                    if iv.active_dur.is_finite() {
                        iv.active_dur.as_secs_f64()
                    } else {
                        1e6
                    }
                } else {
                    iv.simple_dur.as_secs_f64()
                };
                let begin_ms = vecanim_ir::secs_to_ms_round_i32(begin_s);
                let dur_ms = vecanim_ir::secs_to_ms_round(dur_s);
                let active_dur_ms = if is_hold_first {
                    if iv.active_dur.is_finite() {
                        Some(dur_ms)
                    } else {
                        None
                    }
                } else if track.timing.indefinite && !iv.end.is_finite() {
                    None
                } else if iv.active_dur.is_finite() {
                    let act_ms = if iv.active_dur <= SmilTime::ZERO {
                        0
                    } else if dur_ms == 0 {
                        vecanim_ir::secs_to_ms_round(iv.active_dur.as_secs_f64())
                    } else {
                        // Derive `active_dur_ms` from quantized `dur_ms` and exact cycle+progress
                        // so integer repeats (e.g. `100.4ms * 100`) end at exact cycle boundaries
                        // and fractional repeats preserve their non-zero remainder.
                        let (cycle, frac) =
                            SmilTime::frozen_progress(iv.active_dur, iv.simple_dur);
                        let full = u64::try_from(cycle).unwrap_or(0);
                        let d64 = u64::from(dur_ms);
                        let total = if frac >= 1.0 - 1e-12 {
                            full.saturating_add(1).saturating_mul(d64)
                        } else if frac <= 1e-12 {
                            full.saturating_mul(d64)
                        } else {
                            let mut rem = (frac * (d64 as f64)).round() as u64;
                            if d64 >= 2 {
                                rem = rem.clamp(1, d64 - 1);
                            } else {
                                rem = rem.min(d64);
                            }
                            full.saturating_mul(d64).saturating_add(rem)
                        };
                        total.min(u64::from(u32::MAX)) as u32
                    };
                    Some(act_ms)
                } else {
                    None
                };
                let cycle_period_ms = track
                    .timing
                    .cycle_period
                    .map(|p| vecanim_ir::secs_to_ms_round(p.as_secs_f64()))
                    .filter(|&p| p > 0);
                let mut keyframes: Vec<IrKeyframe> = Vec::with_capacity(norm_kfs.len());
                let mut prev_discrete = false;
                for &(offset, easing, ref val) in &norm_kfs {
                    let raw_ms = offset.clamp(0.0, 1.0) * f64::from(dur_ms);
                    let time_ms = if prev_discrete {
                        ((raw_ms - 1e-6).ceil().max(0.0) as u32).min(dur_ms)
                    } else {
                        (raw_ms.round().max(0.0) as u32).min(dur_ms)
                    };
                    keyframes.push(IrKeyframe {
                        time_ms,
                        easing,
                        value: val.clone(),
                    });
                    prev_discrete = matches!(easing, IrSegEasing::Discrete);
                }
                out_tracks.push(IrTrack {
                    target_node: target_ir_idx,
                    channel,
                    timing: IrTrackTiming {
                        begin_ms,
                        dur_ms,
                        cycle_period_ms,
                        active_dur_ms,
                        fill_forwards: track.timing.fill_forwards,
                        fill_backwards: track.timing.fill_backwards && iv_idx == 0,
                        open_start_closed_end: false,
                        direction: IrDirection::Normal,
                    },
                    keyframes,
                });
            }
        }
    }

    // 2. Pre-collect all CSS geometry-animated nodes so parent `transform-box: fill-box` / `stroke-box`
    // checks see child geometry animations regardless of document order.
    for elem in doc.descendants().filter(|n| n.is_element()) {
        let (bindings, _, _) = resolve_element_css(elem, css);
        for binding in &bindings {
            if let Some(kfs) = css.keyframes.get(&binding.name) {
                for kf in kfs {
                    if kf.props.keys().any(|prop| {
                        matches!(
                            prop.as_str(),
                            "x" | "y"
                                | "width"
                                | "height"
                                | "rx"
                                | "ry"
                                | "cx"
                                | "cy"
                                | "r"
                                | "x1"
                                | "y1"
                                | "x2"
                                | "y2"
                                | "d"
                                | "stroke-width"
                        )
                    }) {
                        geom_animated_nodes.insert(elem.id());
                    }
                    if kf.props.contains_key("transform") {
                        transform_animated_nodes.insert(elem.id());
                    }
                }
            }
        }
    }

    // 3. Lower CSS `@keyframes` animations.
    for elem in doc.descendants().filter(|n| n.is_element()) {
        let (bindings, origin_opt, transform_box) = resolve_element_css(elem, css);
        if bindings.is_empty() {
            continue;
        }
        // Only count bindings that actually match an existing non-empty `@keyframes` rule.
        let active_bindings: Vec<&CssAnimBinding> = bindings
            .iter()
            .filter(|b| {
                css.keyframes
                    .get(&b.name)
                    .is_some_and(|frames| !frames.is_empty())
            })
            .collect();
        if active_bindings.is_empty() {
            continue;
        }
        let &target_ir_idx = node_map.get(&elem.id())?;
        let target_ir_node = nodes.get(target_ir_idx as usize)?;
        let (ox, oy) = resolve_transform_origin(
            origin_opt.as_deref(),
            transform_box,
            elem,
            css,
            base_view_box,
            &empty_overrides,
            None,
        );
        let (_, _, ref_w, ref_h) = resolve_transform_reference_box(
            transform_box,
            elem,
            css,
            base_view_box,
            &empty_overrides,
        );

        let dash_scale = if let Some(raw_pl) = elem.attribute("pathLength") {
            let pl: f32 = raw_pl.trim().parse().ok()?;
            if pl.is_finite() && pl > 0.0 {
                let actual =
                    element_geometric_length(elem, &empty_overrides, Some(base_view_box))?;
                actual / pl
            } else {
                1.0
            }
        } else {
            1.0
        };

        for binding in active_bindings {
            if binding.paused {
                return None;
            }
            let kfs = css.keyframes.get(&binding.name)?;
            let mut props: Vec<String> = Vec::new();
            for kf in kfs {
                for prop in kf.props.keys() {
                    if !props.contains(prop) {
                        props.push(prop.clone());
                    }
                }
            }
            props.sort();

            let dur_ms = vecanim_ir::secs_to_ms_round(binding.dur);
            let active_dur_ms = if binding.indefinite {
                None
            } else {
                let rep = binding.repeat_count.max(0.0);
                let act_ms = if rep <= 0.0 || !rep.is_finite() {
                    0
                } else if dur_ms == 0 {
                    vecanim_ir::secs_to_ms_round(binding.dur * rep)
                } else {
                    let d64 = u64::from(dur_ms);
                    let nearest = rep.round();
                    let total = if (rep - nearest).abs() <= 1e-12 {
                        let k = if nearest >= u64::MAX as f64 {
                            u64::MAX
                        } else {
                            nearest as u64
                        };
                        k.saturating_mul(d64)
                    } else {
                        let floor_rep = rep.floor();
                        let full = if floor_rep >= u64::MAX as f64 {
                            u64::MAX
                        } else {
                            floor_rep as u64
                        };
                        let frac = (rep - floor_rep).clamp(0.0, 1.0);
                        let mut rem = (frac * (d64 as f64)).round() as u64;
                        if d64 >= 2 {
                            rem = rem.clamp(1, d64 - 1);
                        } else {
                            rem = rem.min(d64);
                        }
                        full.saturating_mul(d64).saturating_add(rem)
                    };
                    total.min(u64::from(u32::MAX)) as u32
                };
                Some(act_ms)
            };
            let timing = IrTrackTiming {
                begin_ms: vecanim_ir::secs_to_ms_round_i32(binding.delay),
                dur_ms,
                cycle_period_ms: None,
                active_dur_ms,
                fill_forwards: binding.fill_forwards,
                fill_backwards: binding.fill_backwards,
                open_start_closed_end: false,
                direction: css_dir_to_ir(binding.direction),
            };
            let offset_to_ms = |off: f64, is_after_discrete: bool| -> u32 {
                let raw = off.clamp(0.0, 1.0) * f64::from(dur_ms);
                if is_after_discrete {
                    ((raw - 1e-6).ceil().max(0.0) as u32).min(dur_ms)
                } else {
                    (raw.round().max(0.0) as u32).min(dur_ms)
                }
            };
            let default_easing = css_easing_to_ir(binding.easing);

            for prop in props {
                let mut stops: Vec<(f64, String, IrSegEasing)> = Vec::new();
                for kf in kfs {
                    if let Some(val) = kf.props.get(&prop) {
                        let e = kf
                            .timing_function
                            .map(css_easing_to_ir)
                            .unwrap_or(default_easing);
                        stops.push((kf.offset, val.clone(), e));
                    }
                }
                if stops.is_empty() {
                    continue;
                }
                stops.sort_by(|a, b| a.0.total_cmp(&b.0));

                if prop == "transform" {
                    if node_has_important_css_prop(elem, "transform", css)
                        || node_has_important_css_prop(elem, "-webkit-transform", css)
                    {
                        continue;
                    }
                    if has_root_viewbox_anim
                        && matches!(transform_box, CssTransformBox::ViewBox)
                        && (stops.iter().any(|(_, v, _)| v.contains('%'))
                            || origin_opt.as_deref().is_some_and(origin_depends_on_viewbox))
                    {
                        return None;
                    }
                    if matches!(
                        transform_box,
                        CssTransformBox::FillBox | CssTransformBox::StrokeBox
                    ) {
                        dynamic_ref_box_nodes.push((elem.id(), transform_box));
                    }
                    transform_animated_nodes.insert(elem.id());
                    let base_tf = match target_ir_node {
                        IrNode::Group(g) => g.transform,
                        IrNode::Shape(s) => s.transform,
                    };
                    let base_is_identity = base_tf == IDENTITY_TRANSFORM;
                    let omits_tf_start = stops[0].0 > 1e-5;
                    let omits_tf_end = stops.last().is_some_and(|s| s.0 < 1.0 - 1e-5);
                    if (omits_tf_start || omits_tf_end)
                        && out_tracks.iter().any(|t| {
                            t.target_node == target_ir_idx
                                && matches!(t.channel, IrChannel::Transform { .. })
                        })
                    {
                        return None;
                    }
                    // Insert implicit 0% / 100% stops if missing. Preserve the authored underlying
                    // transform function list (e.g. `translateX(0px)`) so function-list mismatches
                    // with `rotate(360deg)` fall back to matrix interpolation instead of treating
                    // the underlying identity matrix as `none`.
                    let implicit_tf_str = if omits_tf_start || omits_tf_end {
                        resolve_local_static_prop_value(elem, "transform", css, false)
                            .or_else(|| {
                                resolve_local_static_prop_value(
                                    elem,
                                    "-webkit-transform",
                                    css,
                                    false,
                                )
                            })
                            .or_else(|| elem.attribute("transform").map(str::to_owned))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "none".to_owned())
                    } else {
                        String::new()
                    };
                    if omits_tf_start {
                        if !base_is_identity {
                            return None;
                        }
                        stops.insert(0, (0.0, implicit_tf_str.clone(), default_easing));
                    }
                    if omits_tf_end {
                        if !base_is_identity {
                            return None;
                        }
                        stops.push((1.0, implicit_tf_str, default_easing));
                    }

                    // Parse every stop's transform function list.
                    let mut parsed_stops: Vec<Vec<(String, Vec<TransformArg>)>> =
                        Vec::with_capacity(stops.len());
                    let mut template_ops: Option<Vec<(String, Vec<TransformArg>)>> = None;
                    for (_, raw, _) in &stops {
                        let trimmed = raw.trim();
                        if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                            parsed_stops.push(Vec::new());
                        } else {
                            let funcs: Vec<(String, Vec<TransformArg>)> =
                                parse_css_transform_functions(trimmed)
                                    .into_iter()
                                    .map(canonicalize_transform_func)
                                    .collect();
                            if funcs.is_empty() {
                                return None;
                            }
                            if let Some(ref tmpl) = template_ops {
                                if tmpl.len() != funcs.len()
                                    || !tmpl
                                        .iter()
                                        .zip(&funcs)
                                        .all(|((a, _), (b, _))| a == b)
                                {
                                    return None;
                                }
                            } else {
                                template_ops = Some(funcs.clone());
                            }
                            parsed_stops.push(funcs);
                        }
                    }

                    let Some(tmpl) = template_ops else {
                        // All stops are "none": must still override a non-identity base transform
                        // OR any earlier transform animation track on the same element.
                        let has_prior_tf = out_tracks.iter().any(|t| {
                            t.target_node == target_ir_idx
                                && matches!(t.channel, IrChannel::Transform { .. })
                        });
                        if !base_is_identity || has_prior_tf {
                            let mut kfs_out = Vec::with_capacity(stops.len());
                            for (offset, _, easing) in &stops {
                                kfs_out.push(IrKeyframe {
                                    time_ms: offset_to_ms(*offset, false),
                                    value: IrTrackValue::Mat6(IDENTITY_TRANSFORM),
                                    easing: *easing,
                                });
                            }
                            out_tracks.push(IrTrack {
                                target_node: target_ir_idx,
                                channel: IrChannel::Transform {
                                    op: IrTransformOp::Matrix,
                                    origin: [0.0, 0.0],
                                    additive: false,
                                },
                                timing,
                                keyframes: kfs_out,
                            });
                        }
                        continue;
                    };

                    // Emit one IrTrack per composed transform function in order.
                    for (op_idx, (op_name, _)) in tmpl.iter().enumerate() {
                        let ir_op = match op_name.as_str() {
                            "translate" | "translate3d" => IrTransformOp::Translate,
                            "rotate" | "rotatez" => IrTransformOp::Rotate,
                            "scale" => IrTransformOp::Scale,
                            "skewx" => IrTransformOp::SkewX,
                            "skewy" => IrTransformOp::SkewY,
                            _ => return None,
                        };
                        let mut kfs_out = Vec::with_capacity(stops.len());
                        for (stop_idx, (offset, _, easing)) in stops.iter().enumerate() {
                            let args = if parsed_stops[stop_idx].is_empty() {
                                None
                            } else {
                                Some(&parsed_stops[stop_idx][op_idx].1)
                            };
                            let val = match ir_op {
                                IrTransformOp::Translate => {
                                    let resolve_arg = |idx: usize, dim: f32| -> f32 {
                                        let Some(a) = args.and_then(|v| v.get(idx)) else {
                                            return 0.0;
                                        };
                                        if a.is_percent {
                                            a.value / 100.0 * dim
                                        } else {
                                            a.value
                                        }
                                    };
                                    IrTrackValue::Vec2([
                                        resolve_arg(0, ref_w),
                                        resolve_arg(1, ref_h),
                                    ])
                                }
                                IrTransformOp::Rotate => {
                                    let deg = args
                                        .and_then(|v| v.first())
                                        .map_or(0.0, |a| a.value);
                                    let cx = args
                                        .and_then(|v| v.get(1))
                                        .map_or(0.0, |a| a.value);
                                    let cy = args
                                        .and_then(|v| v.get(2))
                                        .map_or(0.0, |a| a.value);
                                    if cx != 0.0 || cy != 0.0 {
                                        IrTrackValue::Vec3([deg, cx, cy])
                                    } else {
                                        IrTrackValue::Scalar(deg)
                                    }
                                }
                                IrTransformOp::Scale => {
                                    let sx = args
                                        .and_then(|v| v.first())
                                        .map_or(1.0, |a| a.value);
                                    let sy = args
                                        .and_then(|v| v.get(1))
                                        .map_or(sx, |a| a.value);
                                    IrTrackValue::Vec2([sx, sy])
                                }
                                IrTransformOp::SkewX | IrTransformOp::SkewY => {
                                    let deg = args
                                        .and_then(|v| v.first())
                                        .map_or(0.0, |a| a.value);
                                    IrTrackValue::Scalar(deg)
                                }
                                IrTransformOp::Matrix => return None,
                            };
                            let prev_disc = kfs_out
                                .last()
                                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                            kfs_out.push(IrKeyframe {
                                time_ms: offset_to_ms(*offset, prev_disc),
                                easing: *easing,
                                value: val,
                            });
                        }
                        out_tracks.push(IrTrack {
                            target_node: target_ir_idx,
                            channel: IrChannel::Transform {
                                op: ir_op,
                                origin: [ox, oy],
                                additive: op_idx > 0,
                            },
                            timing,
                            keyframes: kfs_out,
                        });
                    }
                    continue;
                }

                // Non-transform CSS property.
                if node_has_important_css_prop(elem, &prop, css) {
                    continue;
                }
                let mut channel_opt = None;
                let mut kfs_out: Vec<IrKeyframe> = Vec::with_capacity(stops.len() + 2);
                let mut resolved_stops: Vec<(f64, IrTrackValue, IrSegEasing)> =
                    Vec::with_capacity(stops.len() + 2);
                for (offset, raw, easing) in &stops {
                    let (ch, tv) = attr_to_ir_channel_and_val(
                        &prop,
                        raw,
                        Some(target_ir_node),
                        dash_scale,
                    )?;
                    channel_opt = Some(ch);
                    resolved_stops.push((*offset, tv, *easing));
                }
                let ch = channel_opt?;
                if matches!(ch, IrChannel::Visibility)
                    && has_visibility_display_conflict(
                        &prop,
                        elem.id(),
                        target_ir_idx,
                        node_vis_flags,
                        &mut seen_vis_attr,
                    )
                {
                    return None;
                }
                if elem.attribute("pathLength").is_some() && changes_path_length(ch) {
                    return None;
                }
                if matches!(ch, IrChannel::RectRx) && elem.attribute("ry").is_none() {
                    return None;
                }
                if matches!(ch, IrChannel::RectRy) && elem.attribute("rx").is_none() {
                    return None;
                }
                let omits_start = resolved_stops[0].0 > 1e-5;
                let omits_end = resolved_stops.last().is_some_and(|s| s.0 < 1.0 - 1e-5);
                if (omits_start || omits_end)
                    && out_tracks
                        .iter()
                        .any(|t| t.target_node == target_ir_idx && t.channel == ch)
                {
                    // Later animation on the same channel omits `0%` or `100%`: per CSS Animations,
                    // its implicit endpoint must take the underlying animated value rather than the
                    // static base value; fall back to `BakedFrames` to preserve layered composition.
                    return None;
                }
                if omits_start {
                    let base = base_value_for_attr(&prop, target_ir_node)?;
                    resolved_stops.insert(0, (0.0, base, default_easing));
                }
                if omits_end {
                    let base = base_value_for_attr(&prop, target_ir_node)?;
                    resolved_stops.push((1.0, base, default_easing));
                }
                let is_vis_or_display = prop.eq_ignore_ascii_case("visibility")
                    || prop.eq_ignore_ascii_case("display");
                for idx_s in 0..resolved_stops.len() {
                    let (offset, ref tv, easing) = resolved_stops[idx_s];
                    let eff_easing = if matches!(ch, IrChannel::Visibility) {
                        IrSegEasing::Discrete
                    } else {
                        easing
                    };
                    let prev_disc = kfs_out
                        .last()
                        .is_some_and(|k| matches!(k.easing, IrSegEasing::Discrete));
                    let t_ms = offset_to_ms(offset, prev_disc);
                    // Per CSS Transitions / Display 4, `visibility` and `display` interpolate as
                    // visible whenever eased progress `p > 0` (for `hidden/none -> visible`) or
                    // `p < 1` (for `visible -> hidden/none`).
                    if is_vis_or_display
                        && let IrTrackValue::Scalar(cur_v) = *tv
                        && let Some(&(next_off, IrTrackValue::Scalar(next_v), _)) =
                            resolved_stops.get(idx_s + 1)
                    {
                        let next_t_ms = offset_to_ms(next_off, true);
                        let span_ms = next_t_ms.saturating_sub(t_ms);
                        let hidden_to_vis = cur_v < 0.5 && next_v >= 0.5;
                        let vis_to_hidden = cur_v >= 0.5 && next_v < 0.5;
                        match easing {
                            IrSegEasing::Steps(cnt, pos) if hidden_to_vis || vis_to_hidden => {
                                let n = u64::from(cnt.max(1));
                                let span = u64::from(span_ms);
                                if hidden_to_vis {
                                    // Visible as soon as step output > 0.
                                    match pos {
                                        vecanim_ir::IrStepPos::JumpStart
                                        | vecanim_ir::IrStepPos::JumpBoth => {
                                            // Output >= 1/n at t = 0, while preserving `0.0` during
                                            // `fill-backwards` (`before_flag == true`).
                                            kfs_out.push(IrKeyframe {
                                                time_ms: t_ms,
                                                easing: IrSegEasing::Steps(
                                                    1,
                                                    vecanim_ir::IrStepPos::JumpStart,
                                                ),
                                                value: IrTrackValue::Scalar(0.0),
                                            });
                                        }
                                        vecanim_ir::IrStepPos::JumpEnd
                                        | vecanim_ir::IrStepPos::JumpNone => {
                                            kfs_out.push(IrKeyframe {
                                                time_ms: t_ms,
                                                easing: IrSegEasing::Discrete,
                                                value: IrTrackValue::Scalar(0.0),
                                            });
                                            let raw_delta = span.div_ceil(n) as u32;
                                            let delta = if raw_delta == 0 && span_ms > 1 {
                                                1
                                            } else {
                                                raw_delta
                                            };
                                            let switch_ms = t_ms.saturating_add(delta);
                                            if switch_ms > t_ms && switch_ms < next_t_ms {
                                                kfs_out.push(IrKeyframe {
                                                    time_ms: switch_ms,
                                                    easing: IrSegEasing::Discrete,
                                                    value: IrTrackValue::Scalar(1.0),
                                                });
                                            }
                                        }
                                    }
                                } else {
                                    // Visible -> hidden: switches to hidden once step output reaches 1.0.
                                    if matches!(pos, vecanim_ir::IrStepPos::JumpStart) && n == 1 {
                                        // `step-start` (`steps(1, jump-start)`) outputs 1.0 at t = 0
                                        // while preserving `1.0` (visible) during `fill-backwards`.
                                        kfs_out.push(IrKeyframe {
                                            time_ms: t_ms,
                                            easing: IrSegEasing::Steps(
                                                1,
                                                vecanim_ir::IrStepPos::JumpStart,
                                            ),
                                            value: IrTrackValue::Scalar(1.0),
                                        });
                                        continue;
                                    }
                                    kfs_out.push(IrKeyframe {
                                        time_ms: t_ms,
                                        easing: IrSegEasing::Discrete,
                                        value: IrTrackValue::Scalar(1.0),
                                    });
                                    let reaches_one_early = match pos {
                                        vecanim_ir::IrStepPos::JumpStart => n >= 2,
                                        vecanim_ir::IrStepPos::JumpNone => n >= 2,
                                        vecanim_ir::IrStepPos::JumpEnd
                                        | vecanim_ir::IrStepPos::JumpBoth => false,
                                    };
                                    if reaches_one_early {
                                        let switch_ms = t_ms.saturating_add(
                                            (span.saturating_mul(n - 1)).div_ceil(n) as u32,
                                        );
                                        if switch_ms > t_ms && switch_ms < next_t_ms {
                                            kfs_out.push(IrKeyframe {
                                                time_ms: switch_ms,
                                                easing: IrSegEasing::Discrete,
                                                value: IrTrackValue::Scalar(0.0),
                                            });
                                        }
                                    }
                                }
                                continue;
                            }
                            IrSegEasing::CubicBezier([x1, y1, x2, y2])
                                if (hidden_to_vis && (y1 < 0.0 || y2 < 0.0))
                                    || (vis_to_hidden && (y1 > 1.0 || y2 > 1.0)) =>
                            {
                                kfs_out.push(IrKeyframe {
                                    time_ms: t_ms,
                                    easing: eff_easing,
                                    value: tv.clone(),
                                });
                                if span_ms > 1 {
                                    let target_y = if hidden_to_vis { 0.0_f64 } else { 1.0_f64 };
                                    let by = |u: f64| -> f64 {
                                        let s = 1.0 - u;
                                        3.0 * s * s * u * f64::from(y1)
                                            + 3.0 * s * u * u * f64::from(y2)
                                            + u * u * u
                                    };
                                    let bx = |u: f64| -> f64 {
                                        let s = 1.0 - u;
                                        3.0 * s * s * u * f64::from(x1)
                                            + 3.0 * s * u * u * f64::from(x2)
                                            + u * u * u
                                    };
                                    let is_vis_at = |d: f64| -> bool {
                                        if hidden_to_vis { d > 0.0 } else { d < 0.0 }
                                    };
                                    // Partition `(0, 1)` at exact analytic extrema of `by'(u) = 0` so
                                    // `by(u)` is strictly monotonic on every sub-interval and narrow
                                    // double-crossings of `target_y` are never missed.
                                    let a_q = 1.0 - 3.0 * f64::from(y2) + 3.0 * f64::from(y1);
                                    let b_q = 2.0 * (f64::from(y2) - 2.0 * f64::from(y1));
                                    let c_q = f64::from(y1);
                                    let mut knots = [0.0_f64; 4];
                                    let mut knot_len = 0usize;
                                    knots[knot_len] = 1e-6;
                                    knot_len += 1;
                                    if a_q.abs() < 1e-12 {
                                        if b_q.abs() > 1e-12 {
                                            let r = -c_q / b_q;
                                            if r > 1e-6 && r < 1.0 - 1e-6 {
                                                knots[knot_len] = r;
                                                knot_len += 1;
                                            }
                                        }
                                    } else {
                                        let disc = b_q * b_q - 4.0 * a_q * c_q;
                                        if disc >= 0.0 {
                                            let sq = disc.sqrt();
                                            let r1 = (-b_q - sq) / (2.0 * a_q);
                                            let r2 = (-b_q + sq) / (2.0 * a_q);
                                            let (lo_r, hi_r) = if r1 <= r2 { (r1, r2) } else { (r2, r1) };
                                            if lo_r > 1e-6 && lo_r < 1.0 - 1e-6 {
                                                knots[knot_len] = lo_r;
                                                knot_len += 1;
                                            }
                                            if hi_r > 1e-6
                                                && hi_r < 1.0 - 1e-6
                                                && (hi_r - lo_r).abs() > 1e-12
                                            {
                                                knots[knot_len] = hi_r;
                                                knot_len += 1;
                                            }
                                        }
                                    }
                                    knots[knot_len] = 1.0 - 1e-6;
                                    knot_len += 1;
                                    let mut cur_vis = !hidden_to_vis;
                                    let mut transitions: Vec<(u32, bool)> = Vec::new();
                                    let mut prev_u = knots[0];
                                    let mut prev_vis = is_vis_at(by(prev_u) - target_y);
                                    if prev_vis != cur_vis {
                                        transitions.push((1, prev_vis));
                                        cur_vis = prev_vis;
                                    }
                                    for &cur_u in &knots[1..knot_len] {
                                        let next_vis = is_vis_at(by(cur_u) - target_y);
                                        if next_vis != prev_vis {
                                            let (mut lo, mut hi) = (prev_u, cur_u);
                                            for _ in 0..56 {
                                                let mid = 0.5 * (lo + hi);
                                                if is_vis_at(by(mid) - target_y) == prev_vis {
                                                    lo = mid;
                                                } else {
                                                    hi = mid;
                                                }
                                            }
                                            let delta = ((bx(hi) * f64::from(span_ms)).ceil() as u32)
                                                .clamp(1, span_ms - 1);
                                            if let Some(last) = transitions.last_mut()
                                                && last.0 == delta
                                            {
                                                last.1 = next_vis;
                                            } else if next_vis != cur_vis {
                                                transitions.push((delta, next_vis));
                                            }
                                            cur_vis = next_vis;
                                        }
                                        prev_u = cur_u;
                                        prev_vis = next_vis;
                                    }
                                    for (delta, vis) in transitions {
                                        kfs_out.push(IrKeyframe {
                                            time_ms: t_ms.saturating_add(delta),
                                            easing: IrSegEasing::Discrete,
                                            value: IrTrackValue::Scalar(if vis { 1.0 } else { 0.0 }),
                                        });
                                    }
                                }
                                continue;
                            }
                            _ => {
                                kfs_out.push(IrKeyframe {
                                    time_ms: t_ms,
                                    easing: eff_easing,
                                    value: tv.clone(),
                                });
                                if hidden_to_vis && next_t_ms > t_ms + 1 {
                                    kfs_out.push(IrKeyframe {
                                        time_ms: t_ms + 1,
                                        easing: IrSegEasing::Discrete,
                                        value: IrTrackValue::Scalar(1.0),
                                    });
                                }
                                continue;
                            }
                        }
                    }
                    kfs_out.push(IrKeyframe {
                        time_ms: t_ms,
                        easing: eff_easing,
                        value: tv.clone(),
                    });
                }
                if matches!(ch, IrChannel::StrokeDasharray) {
                    let mut vals: Vec<IrTrackValue> =
                        kfs_out.iter().map(|k| k.value.clone()).collect();
                    if !normalize_dash_keyframes(&mut vals) {
                        return None;
                    }
                    for (kf, v) in kfs_out.iter_mut().zip(vals) {
                        kf.value = v;
                    }
                }
                if matches!(ch, IrChannel::PathMorph) {
                    let first = match kfs_out.first().map(|k| &k.value) {
                        Some(IrTrackValue::PathCmds(c)) => c,
                        _ => return None,
                    };
                    for kf in &kfs_out[1..] {
                        let IrTrackValue::PathCmds(c) = &kf.value else {
                            return None;
                        };
                        if !path_cmds_tags_match(first, c) {
                            return None;
                        }
                    }
                }
                if prop.eq_ignore_ascii_case("display")
                    || matches!(
                        ch,
                        IrChannel::StrokeWidth
                            | IrChannel::PathMorph
                            | IrChannel::RectX
                            | IrChannel::RectY
                            | IrChannel::RectW
                            | IrChannel::RectH
                            | IrChannel::RectRx
                            | IrChannel::RectRy
                            | IrChannel::CircleCx
                            | IrChannel::CircleCy
                            | IrChannel::CircleR
                            | IrChannel::EllipseCx
                            | IrChannel::EllipseCy
                            | IrChannel::EllipseRx
                            | IrChannel::EllipseRy
                            | IrChannel::LineX1
                            | IrChannel::LineY1
                            | IrChannel::LineX2
                            | IrChannel::LineY2
                    )
                {
                    geom_animated_nodes.insert(elem.id());
                }
                out_tracks.push(IrTrack {
                    target_node: target_ir_idx,
                    channel: ch,
                    timing,
                    keyframes: kfs_out,
                });
            }
        }
    }

    if has_root_viewbox_anim && smil_viewbox_origin_rel {
        return None;
    }
    for (tf_node_id, tf_box) in &dynamic_ref_box_nodes {
        if matches!(tf_box, CssTransformBox::FillBox | CssTransformBox::StrokeBox)
            && let Some(tf_elem) = doc.get_node(*tf_node_id)
            && tf_elem.descendants().any(|d| {
                geom_animated_nodes.contains(&d.id())
                    || (d.id() != *tf_node_id && transform_animated_nodes.contains(&d.id()))
            })
        {
            return None;
        }
    }

    Some(out_tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smil_stroke_animation_samples_intermediate_dashoffset() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
            <path d="M4 21v-1" stroke="currentColor" stroke-dasharray="28" stroke-dashoffset="28">
                <animate attributeName="stroke-dashoffset" dur="0.4s" fill="freeze" values="28;0"/>
            </path>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("SMIL animation detected");
        assert!(!spec.loops());
        assert!((spec.duration_ms() - 400.0).abs() < 1.0);
        let frames = sample_svg_frames(svg, 5, Some(Rgb::new(0x25, 0x63, 0xeb)));
        assert_eq!(frames.len(), 5);
        assert!(!frames[2].contains("<animate"));
        assert!(frames[2].contains("stroke=\"#2563eb\""));
        assert!(frames[2].contains("stroke-dashoffset=\"14\""));
        assert!(frames[4].contains("stroke-dashoffset=\"0\""));
    }

    #[test]
    fn css_single_stop_rotation_interpolates_from_zero_to_360() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.spin{transform-origin:center;animation:rot 1s linear infinite}@keyframes rot{100%{transform:rotate(360deg)}}</style>
            <g class="spin"><circle cx="12" cy="4" r="2"/></g>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("CSS animation detected");
        assert!(spec.loops());
        let start = sample_svg_at(svg, 0.0, None);
        let mid = sample_svg_at(svg, 0.5, None);
        assert!(!mid.contains("@keyframes"));
        assert!(start.contains("rotate(0)"));
        assert!(mid.contains("rotate(180)"));
        assert_ne!(start, mid);
    }

    #[test]
    fn css_backwards_and_both_fill_modes_apply_start_keyframe_during_delay() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
            <style>@keyframes fade{from{opacity:0}to{opacity:1}}@keyframes stroke{from{stroke-dasharray:1;stroke-dashoffset:1}to{stroke-dasharray:1;stroke-dashoffset:0}}</style>
            <line x1="2" x2="22" y1="12" y2="12" stroke="currentColor" pathLength="1" style="animation:fade 0.12s cubic-bezier(0.65,0,0.35,1) 0.08s both,stroke 0.5s cubic-bezier(0.65,0,0.35,1) 0.08s both"/>
            <circle cx="12" cy="12" r="2" style="animation:fade 0.2s linear 0.08s none"/>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("inline animation detected");
        assert!(!spec.loops());
        assert!((spec.duration_ms() - 580.0).abs() < 1.0);
        let t0 = sample_svg_at(svg, 0.0, None);
        assert!(t0.contains("opacity=\"0\""), "delayed `both` line must hide at t=0: {t0}");
        assert!(
            t0.contains("stroke-dasharray=\"20\"")
                && t0.contains("stroke-dashoffset=\"20\"")
                && !t0.contains("pathLength"),
            "delayed `both` line must scale pathLength=1 dashoffset=1 to geometric length 20 at t=0: {t0}"
        );
        assert!(t0.contains("<circle cx=\"12\" cy=\"12\" r=\"2\"/>"), "delayed `none` circle keeps base attributes at t=0: {t0}");
        let t_end = sample_svg_at(svg, 0.58, None);
        assert!(t_end.contains("stroke-dashoffset=\"0\""));
    }

    #[test]
    fn css_cascade_supports_longhands_before_name_and_animation_none_cancel() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>
                .timing{animation-duration:2s;animation-iteration-count:infinite}
                .named{animation-name:f}
                .off{animation:none}
                @keyframes f{100%{opacity:0.2}}
            </style>
            <circle class="timing named" cx="6" cy="12" r="2"/>
            <circle class="timing named off" cx="18" cy="12" r="2"/>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("cascaded animation detected");
        assert!(spec.loops());
        assert!((spec.duration_ms() - 2000.0).abs() < 1.0);
        let mid = sample_svg_at(svg, 1.0, None);
        // First circle animates, second circle cancelled via `animation: none` has no opacity override.
        assert!(mid.contains("cx=\"6\" cy=\"12\" r=\"2\" opacity="), "{mid}");
        assert!(mid.contains("cx=\"18\" cy=\"12\" r=\"2\"/>"), "{mid}");
    }

    #[test]
    fn css_multiple_transforms_replace_rather_than_concatenate() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>
                .x{animation:move 1s linear infinite,grow 1s linear infinite}
                @keyframes move{0%{transform:translateX(0)}100%{transform:translateX(20px)}}
                @keyframes grow{0%{transform:scale(1)}100%{transform:scale(2)}}
            </style>
            <rect class="x" x="2" y="2" width="4" height="4"/>
        </svg>"#;
        let mid = sample_svg_at(svg, 0.5, None);
        assert!(mid.contains("transform=\"scale(1.5)\""), "last CSS transform must win: {mid}");
        assert!(!mid.contains("translate(10"), "earlier CSS transform must be replaced: {mid}");
    }

    #[test]
    fn css_child_combinator_matches_direct_children_only() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.outer>circle{animation:f 1s linear infinite}@keyframes f{100%{opacity:0}}</style>
            <g class="outer"><circle id="direct" cx="6" cy="12" r="2"/><g><circle id="nested" cx="18" cy="12" r="2"/></g></g>
        </svg>"#;
        let mid = sample_svg_at(svg, 0.5, None);
        assert!(mid.contains("id=\"direct\" cx=\"6\" cy=\"12\" r=\"2\" opacity=\"0.5\""), "{mid}");
        assert!(mid.contains("id=\"nested\" cx=\"18\" cy=\"12\" r=\"2\"/>"), "{mid}");
    }

    #[test]
    fn css_alternate_infinite_samples_full_round_trip() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.a{animation:f 1s linear infinite alternate}@keyframes f{0%{opacity:0}100%{opacity:1}}</style>
            <circle class="a" cx="12" cy="12" r="4"/>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("alternate animation");
        assert!(spec.loops());
        assert!((spec.duration_ms() - 2000.0).abs() < 1.0);
        let frames = sample_svg_frames(svg, 8, None);
        // Index 4 is t=1.0s (peak), index 6 is t=1.5s (halfway back to 0).
        assert!(frames[4].contains("opacity=\"1\""), "{}", frames[4]);
        assert!(frames[6].contains("opacity=\"0.5\""), "{}", frames[6]);
    }

    #[test]
    fn css_transform_overrides_svg_presentation_transform() {
        let svg = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.p{animation:grow 1s linear infinite}@keyframes grow{0%{transform:translate(12px,12px) scale(0)}100%{transform:translate(0,0) scale(1)}}</style>
            <path class="p" d="M12,1A11,11,0,1,0,23,12" transform="translate(12, 12) scale(0)"/>
        </svg>"#;
        let mid = sample_svg_at(svg, 0.5, None);
        assert!(!mid.contains("scale(0)"), "CSS transform must override base scale(0): {mid}");
        assert!(mid.contains("scale(0.5)"), "expected interpolated scale(0.5): {mid}");
    }

    #[test]
    fn smil_cyclic_freeze_tracks_loop_and_respect_sandwich_priority() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
            <rect x="1" y="1" width="10" height="10">
                <animate id="a" begin="0;b.end+0.2s" attributeName="x" dur="0.2s" values="1;13" fill="freeze"/>
                <animate id="b" begin="a.end+0.2s" attributeName="x" dur="0.2s" values="13;1" fill="freeze"/>
            </rect>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("cyclic freeze SMIL");
        assert!(spec.loops());
        assert!((spec.duration_ms() - 800.0).abs() < 1.0);
        // At t=0.1s track `a` is active (1->13 => 7); frozen track `b` from previous cycle must NOT overwrite it.
        let t01 = sample_svg_at(svg, 0.1, None);
        assert!(t01.contains("x=\"7\""), "active track a must beat frozen track b: {t01}");
        // At t=0.3s both frozen; `a` started more recently (0.0 > -0.4), holds 13.
        let t03 = sample_svg_at(svg, 0.3, None);
        assert!(t03.contains("x=\"13\""), "recent frozen track a must hold 13: {t03}");
        // At t=0.5s track `b` is active (13->1 => 7).
        let t05 = sample_svg_at(svg, 0.5, None);
        assert!(t05.contains("x=\"7\""), "active track b must beat frozen track a: {t05}");
        // At t=0.7s both frozen; `b` started more recently (0.4 > 0.0), holds 1.
        let t07 = sample_svg_at(svg, 0.7, None);
        assert!(t07.contains("x=\"1\""), "recent frozen track b must hold 1: {t07}");
    }

    #[test]
    fn smil_finite_multi_begin_is_not_misclassified_as_loop() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
            <circle cx="12" cy="12" r="2">
                <animate begin="0s;1s" attributeName="r" dur="0.2s" values="2;6"/>
            </circle>
        </svg>"#;
        let spec = inspect_svg_animation(svg).expect("finite multi-begin");
        assert!(!spec.loops(), "constant multi-begin must stay OneShot");
        assert!((spec.duration_ms() - 1200.0).abs() < 1.0);
    }

    #[test]
    fn smil_animate_motion_handles_arcs_and_terminates_on_malformed_trailing_numbers() {
        // Malformed trailing number after Z must terminate cleanly without hanging.
        let malformed = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
            <circle cx="0" cy="0" r="1.5">
                <animateMotion dur="1s" path="M0 0 L10 0 Z 5"/>
            </circle>
        </svg>"#;
        let _ = sample_svg_at(malformed, 0.5, None);

        // Valid elliptical arc motion path must travel to endpoint (20, 0).
        let arc_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
            <circle cx="0" cy="0" r="1.5">
                <animateMotion dur="1s" fill="freeze" path="M0 0 A10 10 0 0 1 20 0"/>
            </circle>
        </svg>"#;
        let start = sample_svg_at(arc_svg, 0.0, None);
        let end = sample_svg_at(arc_svg, 1.0, None);
        assert!(start.contains("translate(0 0)"), "{start}");
        assert!(end.contains("translate(20 0)"), "{end}");
    }

    #[test]
    fn path_d_interpolation_preserves_valid_arc_flags() {
        let a = "M0 0 A10 10 0 0 0 20 0";
        let b = "M0 0 A10 10 0 0 1 20 0";
        let mid = interpolate_path_d(a, b, 0.5);
        assert!(!mid.contains("0.5"), "arc flag must never interpolate to 0.5: {mid}");
        assert!(mid == a || mid == b);

        // Same flags with changing endpoint interpolates smoothly.
        let c = "M0 0 A10 10 0 0 1 30 0";
        let mid_ok = interpolate_path_d(b, c, 0.5);
        assert!(mid_ok.contains("25 0"), "{mid_ok}");
    }

    #[test]
    fn svg_transform_origin_defaults_to_view_box_and_honors_fill_box() {
        // Default transform-box on SVG is view-box: dot-revolve & clock hands orbit (12, 12).
        let dot_revolve = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.s{transform-origin:center;animation:rot 1s linear infinite}@keyframes rot{100%{transform:rotate(360deg)}}</style>
            <circle class="s" cx="12" cy="2.5" r="1.5"/>
            <rect class="s" x="11" y="6" width="2" height="7"/>
        </svg>"#;
        let mid = sample_svg_at(dot_revolve, 0.5, None);
        assert_eq!(
            mid.matches("translate(12 12) rotate(180) translate(-12 -12)").count(),
            2,
            "both circle and rect must rotate around viewBox center (12, 12): {mid}"
        );

        // Explicit `transform-box: fill-box` resolves `center` against the element's own box.
        let fill_box = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.s{transform-box:fill-box;transform-origin:center;animation:rot 1s linear infinite}@keyframes rot{100%{transform:rotate(360deg)}}</style>
            <rect class="s" x="11" y="6" width="2" height="7"/>
        </svg>"#;
        let fb_mid = sample_svg_at(fill_box, 0.5, None);
        assert!(
            fb_mid.contains("translate(12 9.5) rotate(180) translate(-12 -9.5)"),
            "fill-box rect must rotate around (12, 9.5): {fb_mid}"
        );
    }

    #[test]
    fn unitless_zero_and_px_geometry_interpolate_smoothly_without_px_leak() {
        let pulse = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.p{animation:g 1s linear infinite}@keyframes g{0%{r:0;opacity:1}100%{r:11px;opacity:0}}</style>
            <circle class="p" cx="12" cy="12" r="0"/>
        </svg>"#;
        let mid = sample_svg_at(pulse, 0.5, None);
        assert!(mid.contains("r=\"5.5\""), "pulse radius must interpolate smoothly: {mid}");
        assert!(!mid.contains("px"), "geometry attribute must not carry px unit: {mid}");
    }

    #[test]
    fn canonical_transform_and_per_keyframe_easing_work_without_attr_leak() {
        let bounce = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.b{animation:up 1s infinite}@keyframes up{0%,60%{animation-timing-function:linear;transform:translate(0)}30%{animation-timing-function:linear;transform:translateY(-6px)}100%{transform:translate(0)}}</style>
            <circle class="b" cx="12" cy="12" r="3"/>
        </svg>"#;
        let quarter = sample_svg_at(bounce, 0.15, None);
        assert!(
            quarter.contains("translate(0 -3)"),
            "translate(0) -> translateY(-6px) must interpolate smoothly to -3: {quarter}"
        );
        assert!(
            !quarter.contains("animation-timing-function"),
            "keyframe timing function must not leak as SVG attribute: {quarter}"
        );
    }

    #[test]
    fn multi_period_looping_spinners_use_lcm_period() {
        let ring_resize = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.g{transform-origin:center;animation:rot 2s linear infinite}.g circle{animation:dash 1.5s ease-in-out infinite}@keyframes rot{100%{transform:rotate(360deg)}}@keyframes dash{0%{stroke-dashoffset:0}100%{stroke-dashoffset:-59}}</style>
            <g class="g"><circle cx="12" cy="12" r="9.5" fill="none" stroke-width="3"/></g>
        </svg>"#;
        let spec = inspect_svg_animation(ring_resize).unwrap();
        assert!(
            (spec.duration_ms() - 6000.0).abs() < 1.0,
            "LCM(2s, 1.5s) should yield 6000ms loop, got {}",
            spec.duration_ms()
        );
    }

    #[test]
    fn non_px_dimensions_stroke_box_and_split_origin_rules_are_preserved() {
        let physical = r#"<svg width="1in" height="1in" xmlns="http://www.w3.org/2000/svg"><circle cx="12" cy="12" r="4"><animate attributeName="opacity" values="0;1" dur="1s"/></circle></svg>"#;
        let sampled = sample_svg_at(physical, 0.5, None);
        assert!(
            !sampled.contains("viewBox=\"0 0 1 1\""),
            "non-px dimensions must not synthesize viewBox: {sampled}"
        );

        let stroke_box = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.s{transform-box:stroke-box;transform-origin:center;animation:rot 1s linear infinite}@keyframes rot{100%{transform:rotate(360deg)}}</style>
            <circle class="s" cx="4" cy="6" r="2"/>
        </svg>"#;
        let sb_mid = sample_svg_at(stroke_box, 0.5, None);
        assert!(
            sb_mid.contains("translate(4 6) rotate(180) translate(-4 -6)"),
            "stroke-box circle must orbit its own box center (4, 6): {sb_mid}"
        );

        let split = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>.a{transform-origin:12px 12px}.b{transform:rotate(180deg)}.c{animation:f 1s infinite}@keyframes f{0%{opacity:0}100%{opacity:1}}</style>
            <circle class="a b c" cx="20" cy="12" r="2"/>
        </svg>"#;
        let split_mid = sample_svg_at(split, 0.5, None);
        assert!(
            split_mid.contains("transform-origin:12px 12px"),
            "split static transform-origin rule must be preserved when sheet has static transform: {split_mid}"
        );
    }

    #[test]
    fn sample_svg_frames_with_bleed_expands_overflowing_scale_and_keeps_inbounds_exact() {
        let angry = r#"<svg fill="none" height="24" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24" width="24" xmlns="http://www.w3.org/2000/svg"><g transform="translate(12 12)"><g><animateTransform attributeName="transform" type="scale" values="1 1;1.2 1.2;1 1" dur="0.6s" fill="freeze"/><g transform="translate(-12 -12)"><circle cx="12" cy="12" r="10"/></g></g></g></svg>"#;
        let (frames, bleed) = sample_svg_frames_with_bleed(angry, 9, None);
        assert!(
            bleed > 0.05 && bleed < 0.15,
            "scale(1.2) circle r=10 stroke=2 must expand viewBox bleed, got {bleed}"
        );
        assert!(
            frames[0].contains("viewBox=\"-") && frames[4].contains("viewBox=\"-"),
            "all frames must share the expanded viewBox: {}",
            frames[4]
        );

        let in_bounds = r#"<svg fill="none" height="24" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24" width="24" xmlns="http://www.w3.org/2000/svg"><circle cx="12" cy="12" r="6"><animate attributeName="opacity" values="0.4;1;0.4" dur="1s" repeatCount="indefinite"/></circle></svg>"#;
        let (clean_frames, clean_bleed) = sample_svg_frames_with_bleed(in_bounds, 5, None);
        assert_eq!(clean_bleed, 0.0);
        assert!(clean_frames[0].contains("viewBox=\"0 0 24 24\""));

        let clipped = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><defs><clipPath id="c"><rect x="0" y="0" width="24" height="24"/></clipPath></defs><g clip-path="url(#c)"><circle cx="12" cy="12" r="10" fill="currentColor"><animateTransform attributeName="transform" type="translate" values="-20 0;20 0" dur="1s"/></circle></g></svg>"#;
        let (_, clipped_bleed) = sample_svg_frames_with_bleed(clipped, 5, None);
        assert_eq!(
            clipped_bleed, 0.0,
            "clipPath-bounded elements must not trigger spurious viewBox bleed"
        );
    }

    #[test]
    fn css_fill_box_uses_path_and_group_geometry_and_swaps_vertical_first_keywords() {
        let arm = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
            <style>
                .arm { transform-box: fill-box; transform-origin: top right; animation: swing 1s linear; }
                .wheel { transform-box: fill-box; transform-origin: center; animation: spin 1s linear; }
                @keyframes swing { 0% { transform: rotate(0deg); } 100% { transform: rotate(-60deg); } }
                @keyframes spin { 0% { transform: rotate(0deg); } 100% { transform: rotate(-360deg); } }
            </style>
            <path class="arm" d="M8 5 L5 8"/>
            <g class="wheel">
                <path d="M4.2,14.5c-.8,2.6.7,5.4,3.3,6.2,1.2.4,2.4.3,3.6-.2"/>
                <path d="M13.8,17.5c.8-2.6-.7-5.4-3.3-6.2-1.2-.4-2.4-.3-3.6.2"/>
            </g>
        </svg>"#;
        let mid = sample_svg_at(arm, 0.5, None);
        assert!(
            mid.contains("translate(8 5) rotate(-30) translate(-8 -5)"),
            "top right on M8 5 L5 8 must pivot at (8, 5): {mid}"
        );
        assert!(
            mid.contains("translate(9 16) rotate(-180) translate(-9 -16)"),
            "wheel group center must pivot at (9, 16): {mid}"
        );
    }

    #[test]
    fn sample_static_pose_keeps_solid_hover_dash_and_advances_past_smil_intro_delays() {
        // Hover-only dash overlay on a solid resting stroke (e.g. animateicons/activity) must
        // return None so callers keep the solid resting static_svg instead of a blank dash gap.
        let activity = r#"<svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="2" xmlns="http://www.w3.org/2000/svg"><path d="M2 12h20"><animate attributeName="stroke-dasharray" calcMode="discrete" values="60 120;none" keyTimes="0;1" dur="1.4s" repeatCount="indefinite"/><animate attributeName="stroke-dashoffset" values="0;-180" dur="1.4s" repeatCount="indefinite"/></path></svg>"#;
        assert!(
            sample_static_pose(activity, None).is_none(),
            "solid resting path with hover dash overlay must not be replaced by a mid-gap pose"
        );

        // Looping SMIL spinner with delayed rings (e.g. svg-loaders/rings) advances steady offset
        // past its begin delays so all expanding rings are visible in the still pose.
        let rings = r#"<svg viewBox="0 0 45 45" width="45" height="45" xmlns="http://www.w3.org/2000/svg"><circle cx="22" cy="22" r="6" stroke-opacity="0"><animate attributeName="r" begin="3s" dur="3s" values="6;22" repeatCount="indefinite"/><animate attributeName="stroke-opacity" begin="3s" dur="3s" values="1;0" repeatCount="indefinite"/></circle></svg>"#;
        let pose = sample_static_pose(rings, None).expect("delayed ring spinner still pose");
        assert!(
            !pose.contains("stroke-opacity=\"0\""),
            "delayed ring spinner still pose must sample in steady state, not before begin=3s: {pose}"
        );

        // Inherited stroke-dasharray on ancestor <g> (e.g. line-md/moon-rising-alt-twotone-loop)
        // must still produce a mid-cycle still pose instead of returning None.
        let inherited_dash = r#"<svg viewBox="0 0 24 24" width="24" height="24" xmlns="http://www.w3.org/2000/svg"><g stroke="currentColor" stroke-dasharray="4"><path d="M12 5h1.5" stroke-dashoffset="4"><animate attributeName="stroke-dashoffset" begin="0.4s" dur="6s" repeatCount="indefinite" keyTimes="0;0.1;0.5;1" values="4;0;0;4"/></path></g></svg>"#;
        assert!(
            sample_static_pose(inherited_dash, None).is_some(),
            "looping dashoffset with inherited ancestor stroke-dasharray must sample a still pose"
        );

        // Purely animated stroke-dasharray without static parent attribute (e.g. ring-resize-smil)
        // must also sample a mid-cycle still pose.
        let anim_only_dash = r#"<svg viewBox="0 0 24 24" width="24" height="24" xmlns="http://www.w3.org/2000/svg"><path d="M2 12h8" stroke="currentColor" stroke-dashoffset="1"><animate attributeName="stroke-dasharray" values="1 99;10 0" dur="1s" repeatCount="indefinite"/></path></svg>"#;
        assert!(
            sample_static_pose(anim_only_dash, None).is_some(),
            "looping stroke-dasharray animation without static parent attribute must sample a still pose"
        );
    }

    #[test]
    fn bleed_handles_rotated_arcs_physical_units_percent_geometry_and_obb_clips() {
        // Real svg-loaders/oval quarter-circle arc rotating around (18,18) fits inside 38×38:
        // transforming curve control points directly must produce zero spurious bleed.
        let oval = r##"<svg width="38" height="38" viewBox="0 0 38 38" xmlns="http://www.w3.org/2000/svg" stroke="#fff"><g fill="none"><g transform="translate(1 1)" stroke-width="2"><circle stroke-opacity=".5" cx="18" cy="18" r="18"/><path d="M36 18c0-9.94-8.06-18-18-18"><animateTransform attributeName="transform" type="rotate" from="0 18 18" to="360 18 18" dur="1s" repeatCount="indefinite"/></path></g></g></svg>"##;
        let (_, oval_bleed) = sample_svg_frames_with_bleed(oval, 8, None);
        assert_eq!(
            oval_bleed, 0.0,
            "rotated quarter-circle inside 38x38 must not trigger spurious bleed, got {oval_bleed}"
        );

        // Physical units without viewBox must never inject a bogus viewBox or bleed.
        let physical = r#"<svg width="1in" height="1in" xmlns="http://www.w3.org/2000/svg"><circle cx="12" cy="12" r="4"><animate attributeName="opacity" values="0;1" dur="1s"/></circle></svg>"#;
        let (phys_frames, phys_bleed) = sample_svg_frames_with_bleed(physical, 4, None);
        assert_eq!(phys_bleed, 0.0);
        assert!(
            !phys_frames[0].contains("viewBox="),
            "physical unit svg without viewBox must not synthesize viewBox: {}",
            phys_frames[0]
        );

        // Percentage geometry must not trigger spurious bleed or distort on viewBox expansion.
        let pct_rect = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><rect width="50%" height="4" fill="currentColor"><animate attributeName="opacity" values="0.3;1" dur="1s"/></rect></svg>"#;
        let (pct_frames, pct_bleed) = sample_svg_frames_with_bleed(pct_rect, 4, None);
        assert_eq!(pct_bleed, 0.0);
        assert!(pct_frames[0].contains("viewBox=\"0 0 24 24\""));

        // objectBoundingBox clipPath covering [0,1]^2 preserves the entire translated rect,
        // so overflowing motion past x=24 must still expand viewBox bleed.
        let obb_clip = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect width="1" height="1"/></clipPath></defs><rect x="20" y="8" width="6" height="6" fill="currentColor" clip-path="url(#obb)"><animateTransform attributeName="transform" type="translate" values="0 0;2 0" dur="1s"/></rect></svg>"#;
        let (_, obb_bleed) = sample_svg_frames_with_bleed(obb_clip, 5, None);
        assert!(
            obb_bleed > 0.1,
            "objectBoundingBox unit clip must not discard overflowing geometry, got {obb_bleed}"
        );

        // FillBox fallback on unparseable transform-origin token (e.g. calc(50%)) must not double-add min.
        let unparseable_origin = r#"<svg width="40" height="40" viewBox="0 0 40 40" xmlns="http://www.w3.org/2000/svg"><style>.r{transform-box:fill-box;transform-origin:calc(50%) center;animation:spin 1s linear}@keyframes spin{0%{transform:rotate(0deg)}100%{transform:rotate(90deg)}}</style><rect class="r" x="10" y="10" width="20" height="20"/></svg>"#;
        let mid = sample_svg_at(unparseable_origin, 0.5, None);
        assert!(
            mid.contains("translate(20 20) rotate(45) translate(-20 -20)"),
            "FillBox unparseable origin must fall back to center (20,20), not min+center (30,20): {mid}"
        );
    }

    #[test]
    fn large_diagonal_motion_expands_bleed_beyond_quarter_and_honors_spline_easing() {
        let bishop = r#"<svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" xmlns="http://www.w3.org/2000/svg"><g><animateTransform attributeName="transform" type="translate" additive="sum" values="0 0;-6 -6;6 6;0 0" dur="1.4s" keyTimes="0;0.3;0.7;1" calcMode="spline" keySplines="0.42 0 0.58 1;0.42 0 0.58 1;0.42 0 0.58 1" fill="freeze"/><animateTransform attributeName="transform" type="rotate" additive="sum" values="0 12 12;-16 12 12;16 12 12;0 12 12" dur="1.4s" keyTimes="0;0.3;0.7;1" calcMode="spline" keySplines="0.42 0 0.58 1;0.42 0 0.58 1;0.42 0 0.58 1" fill="freeze"/><path d="M5 20a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v1a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1z"/></g></svg>"#;
        let (_, bleed) = sample_svg_frames_with_bleed(bishop, 48, None);
        assert!(
            bleed > 0.25 && bleed <= 0.55,
            "chess-bishop diagonal + rotation must expand bleed above 0.25 to avoid base clipping, got {bleed}"
        );
        // At t = 0.14s (1/3 of first 0.42s segment), easeInOut progresses less than linear 1/3 (-2.0).
        let early = sample_svg_at(bishop, 0.14, None);
        let tx = early
            .split("translate(")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|n| n.parse::<f32>().ok())
            .expect("translate x");
        assert!(
            tx > -1.8 && tx < -0.5,
            "easeInOut at 1/3 segment must lag behind linear -2.0: tx={tx} ({early})"
        );
    }

    #[test]
    fn intro_loop_samples_finite_intro_before_steady_loop_and_allows_12s_loops() {
        // GitHub-style intro (0.5s tail draw) followed by indefinite wag loop (2.5s begin=0.5s).
        let gh = r#"<svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" xmlns="http://www.w3.org/2000/svg"><path d="M9 18c-4 2-5-2-7-2" pathLength="1" stroke-dasharray="1"><animate attributeName="stroke-dashoffset" values="1;0" dur="0.5s" fill="freeze"/><animateTransform attributeName="transform" type="rotate" additive="sum" values="0 5 17;-15 5 17;15 5 17;0 5 17" dur="2.5s" begin="0.5s" repeatCount="indefinite"/></path></svg>"#;
        let spec = inspect_svg_animation(gh).expect("github spec");
        assert!(spec.loops(), "IntroLoop must still report loops() == true");
        let intro_frames = match spec.mode {
            PlaybackMode::IntroLoop {
                intro_ms,
                loop_ms,
                intro_frames,
            } => {
                assert!((intro_ms - 500.0).abs() < 1.0, "intro_ms={intro_ms}");
                assert!((loop_ms - 2500.0).abs() < 1.0, "loop_ms={loop_ms}");
                assert!(intro_frames >= 6 && intro_frames < spec.frame_count);
                intro_frames
            }
            other => panic!("expected IntroLoop for finite draw + indefinite wag, got {other:?}"),
        };
        let frames = sample_svg_frames(gh, spec.frame_count, None);
        assert!(
            frames[0].contains("stroke-dasharray=\"7.85")
                && frames[0].contains("stroke-dashoffset=\"7.85")
                && !frames[0].contains("pathLength"),
            "first intro frame must show scaled geometric tail draw start (~7.85): {}",
            frames[0]
        );
        assert!(
            frames[intro_frames].contains("stroke-dashoffset=\"0\""),
            "steady loop start frame must have completed tail draw (dashoffset=0): {}",
            frames[intro_frames]
        );
        assert!(
            frames[intro_frames + 1..].iter().all(|f| f.contains("stroke-dashoffset=\"0\"")),
            "steady loop frames must never replay the intro tail draw"
        );

        // 12s rocket reverse round-trip loop must not be truncated to 9s.
        let rocket = r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><g><animateTransform attributeName="transform" type="translate" additive="sum" values="0 0;3 -2;0 0;-2 1;0 0" dur="12s" repeatCount="indefinite"/><path d="M4 4h4"/></g></svg>"#;
        let r_spec = inspect_svg_animation(rocket).expect("rocket spec");
        assert!(
            (r_spec.duration_ms() - 12000.0).abs() < 1.0,
            "12s loop must preserve full 12000ms period, got {}",
            r_spec.duration_ms()
        );
    }

    #[test]
    fn css_static_inline_and_stylesheet_rules_do_not_override_sampled_animation() {
        let inline_svg = r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity: 0; } to { opacity: 1; } }</style><circle cx="12" cy="12" r="6" style="opacity:0; fill:#111; animation: fade 1s linear both"/></svg>"#;
        let mid = sample_svg_at(inline_svg, 0.5, None);
        assert!(
            mid.contains("opacity=\"0.5\""),
            "expected sampled opacity=0.5, got: {mid}"
        );
        assert!(
            !mid.contains("opacity:0"),
            "static inline opacity:0 must be stripped when animated: {mid}"
        );
        assert!(
            mid.contains("fill:#111"),
            "non-animated inline declaration must be preserved: {mid}"
        );

        let sheet_svg = r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><style>.pulse { opacity: 0; transform: rotate(0deg); animation: pulse 1s linear both; } @keyframes pulse { from { opacity: 0; transform: rotate(0deg); } to { opacity: 1; transform: rotate(90deg); } }</style><rect class="pulse" x="4" y="4" width="16" height="16"/></svg>"#;
        let sheet_mid = sample_svg_at(sheet_svg, 0.5, None);
        assert!(
            sheet_mid.contains("style=\"opacity:0.5\""),
            "sampled opacity must beat stylesheet rule via inline style: {sheet_mid}"
        );
        assert!(
            !sheet_mid.contains("transform: rotate(0deg)"),
            "animated transform must be stripped from stylesheet rule: {sheet_mid}"
        );
    }

    #[test]
    fn discrete_smil_uses_smil_default_key_times_and_left_closed_segments() {
        let loop_discrete = r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><animate attributeName="opacity" values="0;0.5;1" calcMode="discrete" dur="3s" repeatCount="indefinite"/></rect></svg>"#;
        let f0 = sample_svg_at(loop_discrete, 0.0, None);
        let f1 = sample_svg_at(loop_discrete, 1.0, None);
        let f2 = sample_svg_at(loop_discrete, 2.0, None);
        let f29 = sample_svg_at(loop_discrete, 2.9, None);
        assert!(f0.contains("opacity=\"0\""), "t=0.0s: {f0}");
        assert!(f1.contains("opacity=\"0.5\""), "t=1.0s (1/3): {f1}");
        assert!(f2.contains("opacity=\"1\""), "t=2.0s (2/3): {f2}");
        assert!(f29.contains("opacity=\"1\""), "t=2.9s: {f29}");

        let explicit_kt = r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><animate attributeName="visibility" values="visible;hidden" keyTimes="0;0.5" calcMode="discrete" dur="2s" repeatCount="indefinite"/></rect></svg>"#;
        assert!(sample_svg_at(explicit_kt, 0.99, None).contains("visibility=\"visible\""));
        assert!(sample_svg_at(explicit_kt, 1.0, None).contains("visibility=\"hidden\""));
    }

    #[test]
    fn shared_selector_and_static_inline_transform_are_preserved_when_not_transform_animated() {
        let shared = r#"<svg viewBox="0 0 32 32" xmlns="http://www.w3.org/2000/svg"><style>.a, .b { transform: translateX(8px); fill: #222; } .a { animation: move 1s linear both; } @keyframes move { from { transform: translateX(0px); } to { transform: translateX(16px); } }</style><rect class="a" width="4" height="4"/><rect class="b" width="4" height="4"/></svg>"#;
        let mid = sample_svg_at(shared, 0.5, None);
        assert!(
            mid.contains(".b{transform: translateX(8px);fill: #222}"),
            "static sibling .b must keep its transform: {mid}"
        );
        assert!(
            mid.contains(".a{fill: #222}"),
            "animated .a must retain non-transform props while dropping static transform: {mid}"
        );

        let static_inline = r#"<svg viewBox="0 0 32 32" xmlns="http://www.w3.org/2000/svg"><g transform="translate(2 0)" style="transform:translateX(10px)"><rect width="4" height="4"><animate attributeName="opacity" values="0;1" dur="1s"/></rect></g></svg>"#;
        let opacity_mid = sample_svg_at(static_inline, 0.5, None);
        assert!(
            opacity_mid.contains("style=\"transform:translateX(10px)\""),
            "static inline CSS transform must not be stripped when no transform animation ran: {opacity_mid}"
        );

        // Inactive delay/post-end windows keep static CSS transform; active window replaces it.
        let delayed = r#"<svg viewBox="0 0 32 32" xmlns="http://www.w3.org/2000/svg"><style>.a { transform: translateX(8px); animation: move 1s linear 1s; } @keyframes move { from { transform: translateX(0px); } to { transform: translateX(16px); } }</style><rect class="a" width="4" height="4"/></svg>"#;
        assert!(sample_svg_at(delayed, 0.5, None).contains("transform: translateX(8px)"));
        assert!(!sample_svg_at(delayed, 1.5, None).contains("transform: translateX(8px)"));
        assert!(sample_svg_at(delayed, 2.5, None).contains("transform: translateX(8px)"));

        // Split rule with transform-origin keeps origin on static sibling .b and drops it on animated .a.
        let shared_origin = r#"<svg viewBox="0 0 32 32" xmlns="http://www.w3.org/2000/svg"><style>.a, .b { transform: rotate(15deg); transform-origin: 12px 12px; } .a { animation: spin 1s linear both; } @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }</style><rect class="a" width="4" height="4"/><rect class="b" width="4" height="4"/></svg>"#;
        let origin_mid = sample_svg_at(shared_origin, 0.5, None);
        assert!(origin_mid.contains(".b{transform: rotate(15deg);transform-origin: 12px 12px}"));
        assert!(!origin_mid.contains(".a{transform-origin"));

        // Root <svg transform="..."> wraps children in <g transform="..."> without duplicating transform on <svg>.
        let root_t = r#"<svg viewBox="0 0 32 32" transform="translate(5 0)" xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4"><animate attributeName="opacity" values="0;1" dur="1s"/></rect></svg>"#;
        let root_mid = sample_svg_at(root_t, 0.5, None);
        assert!(root_mid.contains("<g transform=\"translate(5 0)\">"));
        assert!(!root_mid.starts_with("<svg viewBox=\"0 0 32 32\" transform="), "root transform must not duplicate: {root_mid}");
    }

    #[test]
    fn path_length_dashes_are_converted_to_geometric_lengths_for_usvg_compat() {
        // Real `lucide-animated/check` path: M4 12 9 17L20 6 has length hypot(5,5)+hypot(11,11) ≈ 22.627
        let check = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M4 12 9 17L20 6" pathLength="1" stroke-dasharray="1"><animate attributeName="stroke-dashoffset" values="1;0" dur="0.4s" fill="freeze"/></path></svg>"#;
        let mid = sample_svg_at(check, 0.2, None);
        assert!(!mid.contains("pathLength"), "pathLength must be stripped after scaling: {mid}");
        assert!(mid.contains("stroke-dasharray=\"22.6"), "dasharray must be scaled to ~22.63: {mid}");
        assert!(mid.contains("stroke-dashoffset=\"11.3"), "dashoffset at t=0.5 must be ~11.31: {mid}");

        // Multi-subpath must NOT count invisible M jump distance: two 10-unit segments = 20, not 10+10+10=30.
        assert!((svg_path_length("M0 0L10 0M20 0L30 0") - 20.0).abs() < 0.05);

        // Static pose normalization (like `lucide-animated/brain` & `airplane` lines).
        let static_brain = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 18V5" pathLength="1" stroke-dasharray="1 1" stroke-dashoffset="0"/><line x1="5" x2="1" y1="15" y2="19" pathLength="1" stroke-dasharray="1 1" stroke-dashoffset="-2"/></svg>"#;
        let resolved = resolve_path_length_dashes(static_brain);
        assert!(!resolved.contains("pathLength"), "resolved: {resolved}");
        assert!(resolved.contains("stroke-dasharray=\"13 13\""), "M12 18V5 length=13: {resolved}");
        assert!(resolved.contains("stroke-dashoffset=\"-11.3"), "line len=hypot(4,4)=5.657 -> -2x = -11.31: {resolved}");

        // Non-pathLength SVGs return Borrowed without allocation.
        let plain = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M0 0h24"/></svg>"#;
        assert!(matches!(resolve_path_length_dashes(plain), std::borrow::Cow::Borrowed(_)));

        // R13 A-08: Unanimated inline `style="stroke-dasharray:0.25 0.25"` must NOT be stripped
        // when scaling `pathLength` during animated sampling (both animated and static scale to `5 5`).
        let inline_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="currentColor" pathLength="1" stroke-dasharray="1" style="stroke-dasharray:0.25 0.25 !important"><animate attributeName="opacity" values="0;1" dur="1s" fill="freeze"/></path></svg>"#;
        let sampled_dash = sample_svg_at(inline_dash, 0.5, None);
        assert!(!sampled_dash.contains("pathLength"), "pathLength must be stripped: {sampled_dash}");
        assert!(
            sampled_dash.contains("stroke-dasharray=\"20\""),
            "presentation attr must scale to 20: {sampled_dash}"
        );
        assert!(
            sampled_dash.contains("style=\"stroke-dasharray:5 5 !important\""),
            "higher-priority inline dash must survive and scale to 5 5 !important: {sampled_dash}"
        );
        let static_dash = resolve_path_length_dashes(inline_dash);
        assert!(
            static_dash.contains("style=\"stroke-dasharray:5 5 !important\""),
            "static pathLength rewrite must also preserve and scale inline dash: {static_dash}"
        );

        // R13 A-08 counterpart: When `stroke-dasharray` IS animated, animated value overrides inline style.
        let anim_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="currentColor" pathLength="1" style="stroke-dasharray:0.25 0.25"><animate attributeName="stroke-dasharray" values="0 1;1 0" dur="1s" fill="freeze"/></path></svg>"#;
        let sampled_anim_dash = sample_svg_at(anim_dash, 1.0, None);
        assert!(
            sampled_anim_dash.contains("stroke-dasharray=\"20 0\""),
            "animated dash must scale to 20 0: {sampled_anim_dash}"
        );
        assert!(
            !sampled_anim_dash.contains("5 5"),
            "animated dash must strip static inline dash: {sampled_anim_dash}"
        );

        // R14 F-07: Negative coordinates on `<line>` compute full geometric length (`20`, not `10`).
        let neg_line = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-12 0 24 10"><line x1="-10" y1="5" x2="10" y2="5" pathLength="1" stroke="red" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_neg = resolve_path_length_dashes(neg_line);
        assert!(!resolved_neg.contains("pathLength"), "{resolved_neg}");
        assert!(
            resolved_neg.contains("stroke-dasharray=\"10 10\""),
            "expected length 20 -> 10 10, got: {resolved_neg}"
        );

        // R14 F-08: Inherited and `<style>`-provided `stroke-dasharray` scale before stripping `pathLength`.
        let inh_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><g stroke-dasharray="0.5 0.5"><path d="M0 5H20" pathLength="1" stroke="red" stroke-dashoffset="0.25"/></g></svg>"#;
        let resolved_inh = resolve_path_length_dashes(inh_dash);
        assert!(!resolved_inh.contains("pathLength"), "{resolved_inh}");
        assert!(
            resolved_inh.contains("stroke-dashoffset=\"5\"")
                && resolved_inh.contains("style=\"stroke-dasharray:10 10\""),
            "inherited dasharray must be scaled and emitted on path: {resolved_inh}"
        );

        let css_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke-dasharray: 0.5 0.5; }</style><path d="M0 5H20" pathLength="1" stroke="red"/></svg>"#;
        let resolved_css = resolve_path_length_dashes(css_dash);
        assert!(!resolved_css.contains("pathLength"), "{resolved_css}");
        assert!(
            resolved_css.contains("style=\"stroke-dasharray:10 10\""),
            "CSS dasharray must be scaled and emitted on path: {resolved_css}"
        );

        // R14 F-09: Animated `pathLength` added via `<animate>` must NOT be written back and double-scaled.
        let anim_pl = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><path d="M0 5H20" stroke="red" stroke-dasharray="1"><animate attributeName="pathLength" values="1;2" dur="1s" fill="freeze"/></path></svg>"#;
        let sampled_pl = sample_svg_at(anim_pl, 1.0, None);
        assert!(!sampled_pl.contains("pathLength"), "animated pathLength leaked: {sampled_pl}");
        assert!(
            sampled_pl.contains("stroke-dasharray=\"10\""),
            "expected single scale 20/2 = 10, got: {sampled_pl}"
        );
        let re_resolved = resolve_path_length_dashes(&sampled_pl);
        assert!(matches!(re_resolved, std::borrow::Cow::Borrowed(_)));

        // R15 A-07: Animated parent `<g>` `stroke-dashoffset` propagates live value at `t=0.5`
        // into child `<path pathLength="1"/>` (`0.5 * 20 = 10`, not static `0`).
        let anim_parent_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><g stroke="red" stroke-dasharray="0.5 0.5" stroke-dashoffset="0"><animate attributeName="stroke-dashoffset" values="0;1" dur="1s"/><path d="M0 5H20" pathLength="1"/></g></svg>"#;
        let sampled_parent_dash = sample_svg_at(anim_parent_dash, 0.5, None);
        assert!(!sampled_parent_dash.contains("pathLength"), "{sampled_parent_dash}");
        assert!(
            sampled_parent_dash.contains("stroke-dasharray:10 10")
                && sampled_parent_dash.contains("stroke-dashoffset:10"),
            "animated parent dashoffset at t=0.5 must scale to 10: {sampled_parent_dash}"
        );

        // R15 A-08: `<style>path { stroke-dasharray: 0.5 0.5 !important; }</style>` strips `!important`
        // so scaled inline dash wins on `pathLength` path while preserving the winning value on non-pathLength sibling.
        let css_imp_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke-dasharray: 0.5 0.5 !important; stroke: red !important; }</style><path id="a" d="M0 5H20" pathLength="1"/><path id="b" d="M0 8H20" style="stroke-dasharray: 2 2"/></svg>"#;
        let resolved_imp = resolve_path_length_dashes(css_imp_dash);
        assert!(!resolved_imp.contains("pathLength"), "{resolved_imp}");
        assert!(
            !resolved_imp.contains("0.5 0.5 !important"),
            "dash !important must be stripped from <style>: {resolved_imp}"
        );
        assert!(
            resolved_imp.contains("stroke: red !important"),
            "non-dash !important must stay intact in <style>: {resolved_imp}"
        );
        assert!(
            resolved_imp.contains("id=\"a\" d=\"M0 5H20\" style=\"stroke-dasharray:10 10\""),
            "pathLength path must get scaled 10 10: {resolved_imp}"
        );
        assert!(
            resolved_imp.contains("id=\"b\" d=\"M0 8H20\" style=\"stroke-dasharray:0.5 0.5\""),
            "non-pathLength sibling must bake winning <style> !important value: {resolved_imp}"
        );

        // R15 A-09: Percentage `<line x1="50%" x2="20">` resolves against viewBox width (`10` -> `5 5`),
        // while unresolvable `%` without a reliable viewBox refuses rewrite and preserves `pathLength`.
        let pct_line = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10" width="20" height="10"><line x1="50%" x2="20" y1="5" y2="5" pathLength="1" stroke="red" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_pct = resolve_path_length_dashes(pct_line);
        assert!(!resolved_pct.contains("pathLength"), "{resolved_pct}");
        assert!(
            resolved_pct.contains("stroke-dasharray=\"5 5\""),
            "expected length 10 -> 5 5, got: {resolved_pct}"
        );

        let pct_line_no_vb = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%"><line x1="50%" x2="20" y1="5" y2="5" pathLength="1" stroke="red" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_no_vb = resolve_path_length_dashes(pct_line_no_vb);
        assert!(
            matches!(resolved_no_vb, std::borrow::Cow::Borrowed(_)),
            "unresolvable % line without viewBox must keep pathLength untouched: {resolved_no_vb}"
        );

        // R16 B-07: Non-scaled winning `<style> !important` (`none` / `50%`) must still beat inline `0.1 0.1`.
        let imp_none_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke-dasharray: none !important; }</style><path d="M0 5H20" pathLength="1" stroke="red" style="stroke-dasharray:0.1 0.1"/></svg>"#;
        let resolved_imp_none = resolve_path_length_dashes(imp_none_dash);
        assert!(
            resolved_imp_none.contains("style=\"stroke-dasharray:none\"")
                && !resolved_imp_none.contains("2 2"),
            "winning `<style> stroke-dasharray: none !important` must replace losing inline dash: {resolved_imp_none}"
        );

        // R16 B-08: `[pathLength]` attribute selector rules (`path[pathLength] { stroke: red; }`)
        // must be preserved in inline `style` when `pathLength` is stripped.
        let attr_sel_pl = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path[pathLength] { stroke: red; stroke-width: 2 }</style><path d="M0 5H20" pathLength="1" fill="none" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_attr_pl = resolve_path_length_dashes(attr_sel_pl);
        assert!(!resolved_attr_pl.contains("pathLength=\"1\""), "{resolved_attr_pl}");
        assert!(
            resolved_attr_pl.contains("stroke-dasharray=\"10 10\"")
                && resolved_attr_pl.contains("stroke:red")
                && resolved_attr_pl.contains("stroke-width:2"),
            "path[pathLength] declarations must be baked before stripping pathLength: {resolved_attr_pl}"
        );

        // R16 B-09: Nested `<svg width="20" height="20" viewBox="0 0 20 20">` updates viewport for `%` coords.
        let nested_svg_pct = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><svg width="20" height="20" viewBox="0 0 20 20"><line x1="0" x2="100%" y1="5" y2="5" stroke="red" pathLength="1" stroke-dasharray="0.5 0.5"/></svg></svg>"#;
        let resolved_nested_pct = resolve_path_length_dashes(nested_svg_pct);
        assert!(!resolved_nested_pct.contains("pathLength"), "{resolved_nested_pct}");
        assert!(
            resolved_nested_pct.contains("stroke-dasharray=\"10 10\""),
            "nested svg 100% must resolve against inner viewBox 20 (-> 10 10), not outer 100 (-> 50 50): {resolved_nested_pct}"
        );

        // R17 C-07: `<style>path { stroke-dasharray: inherit !important }</style>` with no explicit
        // ancestor dash resolves to initial `none` and strips losing inline `0.1 0.1`.
        let imp_inherit_dash = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke-dasharray: inherit !important }</style><path d="M0 5H20" pathLength="1" stroke="red" style="stroke-dasharray:0.1 0.1"/></svg>"#;
        let resolved_inh_imp = resolve_path_length_dashes(imp_inherit_dash);
        assert!(
            resolved_inh_imp.contains("style=\"stroke-dasharray:none\"")
                && !resolved_inh_imp.contains("2 2"),
            "root inherit !important must resolve to initial none and drop inline 0.1 0.1: {resolved_inh_imp}"
        );

        // R17 C-08: Non-important `path[pathLength] { stroke-dasharray: none }` stays `none` after stripping `pathLength`.
        let pl_sel_none = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path[pathLength] { stroke-dasharray: none }</style><path d="M0 5H20" pathLength="1" stroke="red" stroke-dasharray="0.1 0.1"/></svg>"#;
        let resolved_pl_none = resolve_path_length_dashes(pl_sel_none);
        assert!(!resolved_pl_none.contains("pathLength=\"1\""), "{resolved_pl_none}");
        assert!(
            resolved_pl_none.contains("style=\"stroke-dasharray:none\""),
            "path[pathLength] dasharray:none must be preserved in inline style: {resolved_pl_none}"
        );

        // R17 C-09: Animated `stroke-dashoffset` preserves XML `stroke-dashoffset="1"` when `<style>` selects it.
        let anim_attr_sel = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path[stroke-dashoffset="1"] { stroke: red }</style><path d="M0 5H20" pathLength="1" stroke-dasharray="1" stroke-dashoffset="1"><animate attributeName="stroke-dashoffset" values="1;0" dur="1s"/></path></svg>"#;
        let sampled_attr_sel = sample_svg_at(anim_attr_sel, 0.0, None);
        assert!(
            sampled_attr_sel.contains("stroke-dashoffset=\"1\"")
                && sampled_attr_sel.contains("stroke-dashoffset:20")
                && sampled_attr_sel.contains("stroke-dasharray:20"),
            "animated dash must keep XML stroke-dashoffset=\"1\" and emit scaled inline style: {sampled_attr_sel}"
        );

        // R17 C-10: `<symbol>` percentage geometry refuses rewrite (preserves `pathLength`) because
        // `usvg 0.48.1` resolves `%` inside `<symbol>` against each `<use>` instance's width/height.
        let sym_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><symbol id="s" viewBox="0 0 20 20"><line x2="50%" y1="5" y2="5" stroke="red" pathLength="1" stroke-dasharray="0.5 0.5"/></symbol></defs><use href="#s" width="40" height="40"/></svg>"##;
        let resolved_sym_pct = resolve_path_length_dashes(sym_pct);
        assert!(
            matches!(resolved_sym_pct, std::borrow::Cow::Borrowed(_)),
            "symbol % geometry must stay untouched instead of baking wrong viewBox length: {resolved_sym_pct}"
        );

        // R17 C-11: Static pathLength rewrite must NOT turn XML comments `<!--note-->` into visible text.
        let comment_text = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><text x="0" y="16">A<!--note-->B</text><path d="M0 20H20" pathLength="1" stroke="red" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_comment = resolve_path_length_dashes(comment_text);
        assert!(
            resolved_comment.contains(">AB</text>") && !resolved_comment.contains("note"),
            "XML comment inside <text> must not leak as text: {resolved_comment}"
        );

        // R18 D-06: When BOTH `[stroke-dashoffset]` AND `[style]` exist, animated sampling must NOT
        // inject a new `style="..."` attribute that triggers `path[style] { opacity: 0 }`.
        let dash_and_style_sel = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path[stroke-dashoffset] { stroke: red } path[style] { opacity: 0 }</style><path d="M0 5H20" pathLength="1" stroke-dasharray="1" stroke-dashoffset="1"><animate attributeName="stroke-dashoffset" values="1;0" dur="1s"/></path></svg>"#;
        let sampled_no_style = sample_svg_at(dash_and_style_sel, 0.5, None);
        assert!(
            !sampled_no_style.contains("style=\""),
            "must not inject style attr when [style] selector is present: {sampled_no_style}"
        );

        // R18 D-07: CSS `@keyframes` animating `stroke-dasharray` must NOT override `<style> !important`.
        let css_anim_vs_imp = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke-dasharray: none !important; animation: draw 1s linear; } @keyframes draw { from { stroke-dasharray: 0.5 0.5 } to { stroke-dasharray: 1 1 } }</style><path d="M0 5H20" pathLength="1" stroke="red"/></svg>"#;
        let sampled_imp_wins = sample_svg_at(css_anim_vs_imp, 0.5, None);
        assert!(
            sampled_imp_wins.contains("style=\"stroke-dasharray:none\"")
                && !sampled_imp_wins.contains("15"),
            "!important static dasharray:none must beat CSS @keyframes animation: {sampled_imp_wins}"
        );

        // R18 D-08: Inline CSS comments (`style="/* dash */ stroke-dasharray:0.5 0.5"`) must still scale.
        let commented_inline = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><path d="M0 5H20" pathLength="1" stroke="red" style="/* dash */ stroke-dasharray:0.5 0.5"/></svg>"#;
        let resolved_commented_inline = resolve_path_length_dashes(commented_inline);
        assert!(!resolved_commented_inline.contains("pathLength"), "{resolved_commented_inline}");
        assert!(
            resolved_commented_inline.contains("stroke-dasharray:10 10"),
            "commented inline dash must scale to 10 10: {resolved_commented_inline}"
        );

        // R19 E-06: XML comment inside `<style>` must not hide `[style]` selector from static pathLength rewriting.
        let style_with_xml_comment = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><style>path { stroke: red; }<!--note-->path[style] { opacity: 0; }</style><path d="M0 5H20" pathLength="1" stroke-dasharray="0.5 0.5"/></svg>"#;
        let resolved_xml_comment_style = resolve_path_length_dashes(style_with_xml_comment);
        assert!(
            !resolved_xml_comment_style.contains("style=\""),
            "must detect path[style] after XML comment and avoid injecting style attr: {resolved_xml_comment_style}"
        );

        // R19 E-07: Colon inside CSS comment before property (`style="/* dash: normalized */ stroke-dasharray:0.5 0.5"`)
        // must still scale in both static resolution and animated sampling.
        let colon_in_comment = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><path d="M0 5H20" pathLength="1" stroke="red" style="/* dash: normalized */ stroke-dasharray:0.5 0.5"/></svg>"#;
        let resolved_colon_comment = resolve_path_length_dashes(colon_in_comment);
        assert!(
            !resolved_colon_comment.contains("pathLength"),
            "pathLength should be resolved: {resolved_colon_comment}"
        );
        assert!(
            resolved_colon_comment.contains("stroke-dasharray:10 10"),
            "colon inside CSS comment must not break dash scaling: {resolved_colon_comment}"
        );

        let colon_in_comment_anim = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 10"><path d="M0 5H20" pathLength="1" stroke="red" style="/* dash: normalized */ stroke-dasharray:0.5 0.5"><animate attributeName="opacity" values="0.5;1" dur="1s"/></path></svg>"#;
        let sampled_colon_comment = sample_svg_at(colon_in_comment_anim, 0.5, None);
        assert!(
            !sampled_colon_comment.contains("pathLength"),
            "animated pathLength should be resolved: {sampled_colon_comment}"
        );
        assert!(
            sampled_colon_comment.contains("stroke-dasharray:10 10"),
            "colon inside CSS comment must not break animated dash scaling: {sampled_colon_comment}"
        );

        // R20 F-09: Local `xmlns:xlink` declared on `<use>` must be preserved as valid XML after sampling.
        let local_xlink = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><rect id="r" width="24" height="24"/></defs><use xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="#r"><animate attributeName="opacity" values="0;1" dur="1s"/></use></svg>"##;
        let sampled_xlink = sample_svg_at(local_xlink, 0.5, None);
        assert!(
            Document::parse(&sampled_xlink).is_ok(),
            "sampled SVG with local xmlns:xlink must remain valid XML: {sampled_xlink}"
        );

        // R20 F-10: SMIL `to`-only opacity animation starts from SVG default `1` (not `0`).
        let to_only_opacity = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"><animate attributeName="opacity" to="0" dur="1s"/></rect></svg>"#;
        let sampled_to_only = sample_svg_at(to_only_opacity, 0.5, None);
        assert!(
            sampled_to_only.contains(r#"opacity="0.5""#),
            "to-only opacity animation at 0.5s should be 0.5: {sampled_to_only}"
        );

        // R20 F-11: CSS `@keyframes` implicit `0%` stop must honor inline `style="opacity:0.4"`.
        let css_inline_start = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { to { opacity:0 } }</style><rect width="24" height="24" style="opacity:0.4;animation:fade 1s linear"/></svg>"#;
        let sampled_inline_start = sample_svg_at(css_inline_start, 0.5, None);
        assert!(
            sampled_inline_start.contains(r#"opacity="0.2""#),
            "implicit 0% stop should read inline opacity:0.4 -> 0.2 at 0.5s: {sampled_inline_start}"
        );

        // R20 F-12: Fractional repeatCount (`1.5`, `0.5`) freezes at exact fractional progress (`0.5`).
        let frac_smil = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"><animate attributeName="opacity" values="0;1" dur="1s" repeatCount="1.5" fill="freeze"/></rect></svg>"#;
        let sampled_frac_smil = sample_svg_at(frac_smil, 1.6, None);
        assert!(
            sampled_frac_smil.contains(r#"opacity="0.5""#),
            "repeatCount=1.5 frozen at 1.6s should be 0.5: {sampled_frac_smil}"
        );
        let half_css = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes f { from { opacity:0 } to { opacity:1 } } rect { animation: f 1s linear 0.5 forwards; }</style><rect width="24" height="24"/></svg>"#;
        let sampled_half_css = sample_svg_at(half_css, 0.8, None);
        assert!(
            sampled_half_css.contains("opacity:0.5") || sampled_half_css.contains(r#"opacity="0.5""#),
            "CSS 0.5 iterations forwards at 0.8s should be 0.5: {sampled_half_css}"
        );

        // R20 F-13: SMIL `id.end` syncbase must account for `repeatCount="3"` (ends at 3s, not 1s).
        let syncbase_repeat = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><animate id="a" attributeName="x" values="0;10" dur="1s" repeatCount="3"/><animate attributeName="opacity" values="0;1" begin="a.end" dur="1s" fill="freeze"/></rect></svg>"#;
        let sampled_sync_early = sample_svg_at(syncbase_repeat, 1.5, None);
        assert!(
            sampled_sync_early.contains(r#"opacity="0""#),
            "opacity anim with begin=a.end must not start before 3s: {sampled_sync_early}"
        );
        let sampled_sync_active = sample_svg_at(syncbase_repeat, 3.5, None);
        assert!(
            sampled_sync_active.contains(r#"opacity="0.5""#),
            "opacity anim with begin=a.end should be 0.5 at 3.5s: {sampled_sync_active}"
        );

        // R21-09: `begin="a.end"` where `a` has `repeatCount="indefinite"` must NEVER fire at 0s.
        let indef_end_dep = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><animate id="a" attributeName="x" values="0;10" dur="1s" repeatCount="indefinite"/><animate attributeName="opacity" values="0;1" begin="a.end" dur="1s" fill="freeze"/></rect></svg>"#;
        let sampled_indef_dep = sample_svg_at(indef_end_dep, 0.5, None);
        assert!(
            sampled_indef_dep.contains(r#"opacity="0""#),
            "animation waiting on indefinite a.end must never start: {sampled_indef_dep}"
        );

        // R21-10: `repeatDur="2.5s"` without `repeatCount` (and with `repeatCount="indefinite"`) repeats & freezes at 2.5s.
        let repeat_dur_svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"><animate id="a" attributeName="x" values="0;10" dur="1s" repeatDur="2.5s" fill="freeze"/></rect></svg>"#;
        assert!(sample_svg_at(repeat_dur_svg, 1.5, None).contains(r#"x="5""#));
        assert!(sample_svg_at(repeat_dur_svg, 2.6, None).contains(r#"x="5""#));
        let repeat_dur_indef_rc = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"><animate id="a" attributeName="x" values="0;10" dur="1s" repeatCount="indefinite" repeatDur="2.5s" fill="freeze"/></rect></svg>"#;
        assert!(sample_svg_at(repeat_dur_indef_rc, 2.6, None).contains(r#"x="5""#));

        // R21-11: Cyclic syncbase animation with `repeatCount="1.5"` preserves 2nd iteration & fractional freeze.
        let cyclic_frac = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"><animate id="a" attributeName="x" values="0;10" dur="1s" repeatCount="1.5" begin="0s;a.end+1s" fill="freeze"/></rect></svg>"#;
        assert!(sample_svg_at(cyclic_frac, 1.25, None).contains(r#"x="2.5""#));
        assert!(sample_svg_at(cyclic_frac, 1.75, None).contains(r#"x="5""#));

        // R21-12: Inherited `fill-opacity="0.4"` is used as base value for SMIL `to`-only animation.
        let inherited_to_only = r#"<svg xmlns="http://www.w3.org/2000/svg"><g fill-opacity="0.4"><rect width="24" height="24"><animate attributeName="fill-opacity" to="0" dur="1s"/></rect></g></svg>"#;
        assert!(
            sample_svg_at(inherited_to_only, 0.5, None).contains(r#"fill-opacity="0.2""#),
            "inherited fill-opacity=0.4 -> to=0 at 0.5s should be 0.2"
        );

        // R21-13: SMIL `<animate href="#a"/>` animates ONLY `#a`, NOT parent `<svg>` or `#b`.
        let href_smil = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect id="a" width="12" height="24"/><rect id="b" x="12" width="12" height="24"/><animate href="#a" attributeName="opacity" values="0;1" dur="1s"/></svg>"##;
        let sampled_href = sample_svg_at(href_smil, 0.5, None);
        assert!(
            !sampled_href.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" opacity="#),
            "root <svg> must not receive href-targeted animation: {sampled_href}"
        );
        assert!(
            sampled_href.contains(r#"<rect id="a" width="12" height="24" opacity="0.5"/>"#),
            "#a must receive opacity=0.5: {sampled_href}"
        );

        // R21-14: `<set>` without `dur` stays active indefinitely after `begin`.
        let set_no_dur = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><set attributeName="opacity" to="1" begin="0s"/></rect></svg>"#;
        let sampled_set = sample_svg_at(set_no_dur, 0.5, None);
        assert!(
            sampled_set.contains(r#"opacity="1""#),
            "<set> without dur must remain active at 0.5s: {sampled_set}"
        );

        // R21-15: Implicit 0% CSS `transform` keyframe honors element's static CSS `transform:scale(2)`.
        let css_tf_base = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes grow { to { transform:scale(4) } }</style><rect width="4" height="4" style="transform:scale(2);animation:grow 1s linear"/></svg>"#;
        let sampled_tf_base = sample_svg_at(css_tf_base, 0.5, None);
        assert!(
            sampled_tf_base.contains("scale(3)"),
            "implicit 0% transform from scale(2) -> scale(4) at 0.5s must be scale(3): {sampled_tf_base}"
        );

        // R21-16: Inline `!important` property beats CSS `@keyframes` animation and is NOT stripped.
        let inline_imp_css_anim = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } }</style><rect width="24" height="24" style="opacity:0.8 !important;animation:fade 1s linear"/></svg>"#;
        let sampled_inline_imp = sample_svg_at(inline_imp_css_anim, 0.5, None);
        assert!(
            sampled_inline_imp.contains("opacity:0.8 !important")
                && !sampled_inline_imp.contains(r#"opacity="0.5""#),
            "inline !important must beat CSS animation: {sampled_inline_imp}"
        );

        // R21-17: CSS `animation` cascade honors selector specificity (`#r` beats later `rect`).
        let css_spec_anim = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } #r { animation:fade 2s linear } rect { animation:fade 1s linear }</style><rect id="r" width="24" height="24"/></svg>"##;
        let sampled_spec_anim = sample_svg_at(css_spec_anim, 0.5, None);
        assert!(
            sampled_spec_anim.contains(r#"opacity="0.25""#),
            "#r (2s) must beat later rect (1s) -> opacity 0.25 at 0.5s: {sampled_spec_anim}"
        );

        // R21-18: `animation-name: none, fade` preserves slot index 1 (`2s` duration, NOT `1s`).
        let anim_name_none = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation-name:none,fade; animation-duration:1s,2s; animation-timing-function:linear; }</style><rect width="24" height="24"/></svg>"#;
        let sampled_none_slot = sample_svg_at(anim_name_none, 0.5, None);
        assert!(
            sampled_none_slot.contains(r#"opacity="0.25""#),
            "fade at slot 1 must pair with 2s duration -> opacity 0.25 at 0.5s: {sampled_none_slot}"
        );

        // R21-19: `em` and `ex` units interpolate smoothly (`1em;3em` at 0.25s -> `1.5em`).
        let em_interp = r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0H24" stroke="black"><animate attributeName="stroke-width" values="1em;3em" dur="1s"/></path></svg>"#;
        let sampled_em = sample_svg_at(em_interp, 0.25, None);
        assert!(
            sampled_em.contains(r#"stroke-width="1.5em""#),
            "1em;3em at 0.25s must interpolate to 1.5em: {sampled_em}"
        );

        // R22-06: `<set dur="1s" repeatCount="3"/>` honors repeatCount in both track & `a.end` syncbase.
        let set_repeat = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><set id="a" attributeName="opacity" to="1" dur="1s" repeatCount="3"/><animate attributeName="x" values="0;10" begin="a.end" dur="1s"/></rect></svg>"#;
        let sampled_set_rep = sample_svg_at(set_repeat, 1.5, None);
        assert!(
            sampled_set_rep.contains(r#"opacity="1""#) && !sampled_set_rep.contains(r#"x="5""#),
            "<set repeatCount=3> must stay active at 1.5s and delay a.end to 3s: {sampled_set_rep}"
        );

        // R22-07: `<set begin="0s" end="1s"/>` without `dur` terminates at 1s and fires `a.end` at 1s.
        let set_explicit_end = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><set id="a" attributeName="opacity" to="1" begin="0s" end="1s"/><animate attributeName="x" values="0;10" begin="a.end" dur="1s"/></rect></svg>"#;
        assert!(sample_svg_at(set_explicit_end, 0.5, None).contains(r#"opacity="1""#));
        let sampled_set_after_end = sample_svg_at(set_explicit_end, 1.5, None);
        assert!(
            sampled_set_after_end.contains(r#"opacity="0""#) && sampled_set_after_end.contains(r#"x="5""#),
            "<set end=1s> must deactivate at 1.5s and fire a.end at 1s: {sampled_set_after_end}"
        );

        // R22-08: Multi-begin `begin="0s;2s"` propagates BOTH end times (`1s` and `3s`) to `begin="a.end"`.
        let multi_begin_sync = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><animate id="a" attributeName="x" values="0;10" begin="0s;2s" dur="1s"/><animate attributeName="opacity" values="0;1" begin="a.end" dur="1s"/></rect></svg>"#;
        assert!(
            sample_svg_at(multi_begin_sync, 3.5, None).contains(r#"opacity="0.5""#),
            "second a.end at 3s must trigger opacity=0.5 at 3.5s"
        );

        // R22-09: Dangling `<animate href="#missing"/>` must NOT produce an animation spec.
        let dangling_href = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24"/><animate href="#missing" attributeName="opacity" values="0;1" dur="1s" repeatCount="indefinite"/></svg>"##;
        assert!(inspect_svg_animation(dangling_href).is_none());

        // R22-10: `has_displaced_freeze_end` resolves `<animate href="#r"/>` onto `#r` (not root `<svg>`).
        let href_freeze_anim = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect id="r" x="0" width="4" height="4"/><animate href="#r" attributeName="x" values="0;10" dur="1s" fill="freeze"/></svg>"##;
        let href_freeze_static = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect id="r" x="0" width="4" height="4"/></svg>"#;
        let doc_h = Document::parse(href_freeze_anim).unwrap();
        let sdoc_h = Document::parse(href_freeze_static).unwrap();
        let css_h = parse_stylesheet(&doc_h);
        let sched_h = collect_smil_schedule(&doc_h);
        assert!(has_displaced_freeze_end(
            &doc_h,
            Some(&sdoc_h),
            &css_h,
            &sched_h,
        ));

        // R22-11: Implicit 0% CSS `transform` keyframe honors XML `transform="scale(2)"`.
        let xml_tf_base = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes grow { to { transform: scale(4) } }</style><rect width="4" height="4" transform="scale(2)" style="animation:grow 1s linear"/></svg>"#;
        assert!(
            sample_svg_at(xml_tf_base, 0.5, None).contains("scale(3)"),
            "implicit 0% transform from XML scale(2) -> scale(4) at 0.5s must be scale(3)"
        );

        // R22-12: Separate selectors `.base { transform: scale(2) }` and `.run { animation: grow 1s linear }`
        // must not leave `.base` overriding the sampled `scale(3)` transform.
        let split_tf_sel = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>.base { transform: scale(2) } .run { animation: grow 1s linear } @keyframes grow { from { transform: scale(2) } to { transform: scale(4) } }</style><rect class="base run" width="4" height="4"/></svg>"#;
        let sampled_split_tf = sample_svg_at(split_tf_sel, 0.5, None);
        assert!(
            sampled_split_tf.contains("scale(3)") && !sampled_split_tf.contains("scale(2)"),
            "static .base transform must be stripped when all matching targets are transform-animated: {sampled_split_tf}"
        );

        // R22-13: Declaration order `animation-duration: 2s; animation: fade 1s linear;` lets shorthand reset duration to 1s.
        let decl_order_shorthand = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } } rect { animation-duration: 2s; animation: fade 1s linear; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(decl_order_shorthand, 0.5, None).contains(r#"opacity="0.5""#),
            "later animation shorthand must reset earlier animation-duration to 1s -> opacity 0.5 at 0.5s"
        );

        // R22-14: `animation: none, fade 1s linear; animation-duration: 1s, 2s;` preserves slot 1 for `fade` (2s).
        let shorthand_none_slot = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } } rect { animation: none, fade 1s linear; animation-duration: 1s, 2s; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(shorthand_none_slot, 0.5, None).contains(r#"opacity="0.25""#),
            "none slot in animation shorthand must preserve index 1 (2s) for fade -> opacity 0.25 at 0.5s"
        );

        // R22-15: CSS angle units (`turn`, `rad`, `grad`) convert to degrees (`rotate(0turn)` -> `rotate(1turn)` = `180` at 0.5s).
        let turn_spin = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes spin { from { transform: rotate(0turn) } to { transform: rotate(1turn) } } rect { animation: spin 1s linear }</style><rect x="2" width="4" height="4"/></svg>"#;
        assert!(
            sample_svg_at(turn_spin, 0.5, None).contains("rotate(180)"),
            "0turn -> 1turn at 0.5s must produce rotate(180)"
        );
    }

    #[test]
    fn round23_smil_and_css_regression_contracts() {
        // R23-04: Multi-begin `<set begin="0s;2s" end="1s;3.5s"/>` computes per-instance duration (1.5s for 2nd).
        let multi_set = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="24" height="24" opacity="0"><set id="a" attributeName="opacity" to="1" begin="0s;2s" end="1s;3.5s"/></rect></svg>"#;
        assert!(
            sample_svg_at(multi_set, 3.25, None).contains(r#"opacity="1""#),
            "2nd <set> instance [2s, 3.5s] must be active at 3.25s"
        );
        assert!(
            sample_svg_at(multi_set, 1.5, None).contains(r#"opacity="0""#),
            "gap between [0s,1s] and [2s,3.5s] must revert to base opacity=0"
        );

        // R23-05: Multi-begin `<animate dur="2s" begin="0s;2s" end="1s;4s"/>` does not clamp 2nd instance to 1s.
        let multi_anim = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0"><animate id="a" attributeName="x" values="0;20" dur="2s" begin="0s;2s" end="1s;4s"/></rect></svg>"#;
        assert!(
            sample_svg_at(multi_anim, 3.5, None).contains(r#"x="15""#),
            "2nd <animate> instance at 3.5s (1.5s into 2s dur) must yield x=15"
        );

        // R23-06: `<animateMotion dur="2s" end="1s"/>` must stop at 1s under default fill="remove".
        let motion_end = r#"<svg xmlns="http://www.w3.org/2000/svg"><circle r="2"><animateMotion id="a" path="M0 0L20 0" dur="2s" end="1s"/></circle></svg>"#;
        assert!(
            sample_svg_at(motion_end, 0.5, None).contains("translate(5 0)"),
            "animateMotion active at 0.5s must translate(5 0)"
        );
        assert!(
            !sample_svg_at(motion_end, 1.5, None).contains("translate("),
            "animateMotion past end=1s must revert (no translate)"
        );

        // R23-07: Overlapping starts `begin="0s;1s" dur="2s"` truncate 1st interval's syncbase end to 1s.
        let overlap_restart = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" opacity="0"><animate id="a" attributeName="x" values="0;10" begin="0s;1s" dur="2s"/><animate attributeName="opacity" values="0;1" begin="a.end" dur="1s"/></rect></svg>"#;
        assert!(
            sample_svg_at(overlap_restart, 1.5, None).contains(r#"opacity="0.5""#),
            "restart at 1s must trigger a.end=1s so dependent opacity is 0.5 at 1.5s"
        );

        // R23-08: 33+ begin instances must not be silently truncated in `collect_smil_schedule`.
        let begins_33: String = (0..33)
            .map(|i| format!("{}s", i as f32 * 0.1))
            .collect::<Vec<_>>()
            .join(";");
        let many_begins = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" opacity="0"><animate id="a" attributeName="x" values="0;1" dur="0.05s" begin="{begins_33}"/><animate attributeName="opacity" values="0;1" begin="a.end" dur="0.05s"/></rect></svg>"#
        );
        assert!(
            sample_svg_at(&many_begins, 3.275, None).contains(r#"opacity="0.5""#),
            "33rd begin instance end (3.25s) must propagate to dependent animation"
        );

        // R23-09: One-shot animations longer than 4s must sample through their actual end (6s).
        let oneshot_6s = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0"><animate attributeName="x" values="0;12" dur="6s" fill="freeze"/></rect></svg>"#;
        let spec_6s = inspect_svg_animation(oneshot_6s).expect("6s one-shot spec");
        assert!(
            (spec_6s.duration_ms() - 6_000.0).abs() < 1.0,
            "6s one-shot must keep 6000ms duration, got {}",
            spec_6s.duration_ms()
        );
        let frames_6s = sample_svg_frames(oneshot_6s, spec_6s.frame_count, None);
        assert!(
            frames_6s.last().is_some_and(|f| f.contains(r#"x="12""#)),
            "final frame of 6s one-shot must reach x=12"
        );
        let delayed_5s = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0"><animate attributeName="x" values="0;12" begin="5s" dur="1s" fill="freeze"/></rect></svg>"#;
        let frames_5s = sample_svg_frames(delayed_5s, 24, None);
        assert!(
            frames_5s.last().is_some_and(|f| f.contains(r#"x="12""#)),
            "begin=5s dur=1s one-shot must reach active window and freeze at x=12"
        );

        // R23-10: Negative CSS delay / SMIL begin must not pad total duration.
        let neg_css = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 2s linear -1s forwards }</style><rect width="24" height="24"/></svg>"#;
        let spec_neg_css = inspect_svg_animation(neg_css).expect("neg css spec");
        assert!(
            (spec_neg_css.duration_ms() - 1_000.0).abs() < 1.0,
            "2s dur with -1s delay must finish in 1000ms, got {}",
            spec_neg_css.duration_ms()
        );
        let neg_smil = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0"><animate attributeName="x" values="0;10" begin="-1s" dur="2s" fill="freeze"/></rect></svg>"#;
        let spec_neg_smil = inspect_svg_animation(neg_smil).expect("neg smil spec");
        assert!(
            (spec_neg_smil.duration_ms() - 1_000.0).abs() < 1.0,
            "SMIL begin=-1s dur=2s must finish in 1000ms, got {}",
            spec_neg_smil.duration_ms()
        );

        // R23-11: `animateMotion` across disconnected subpaths must not count M-jump distance.
        let disjoint_motion = r#"<svg xmlns="http://www.w3.org/2000/svg"><circle r="1"><animateMotion path="M0 0L10 0M100 0L110 0" dur="1s"/></circle></svg>"#;
        assert!(
            sample_svg_at(disjoint_motion, 0.25, None).contains("translate(5 0)"),
            "0.25s along two 10-unit subpaths must be at x=5 (not 27.5)"
        );
        assert!(
            sample_svg_at(disjoint_motion, 0.75, None).contains("translate(105 0)"),
            "0.75s along two 10-unit subpaths must be at x=105"
        );

        // R23-12: Dangling `<animate href="#missing" attributeName="opacity" values="0;1"/>` must not override RestAnchor.
        let dangling_draw_in = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect id="r" x="0" width="4" height="4"><animate attributeName="x" values="0;10" dur="1s" fill="freeze"/></rect><animate href="#missing" attributeName="opacity" values="0;1" dur="1s"/></svg>"##;
        let static_r0 = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect id="r" x="0" width="4" height="4"/></svg>"##;
        let (_, anchor_dangling) =
            inspect_svg_animation_with_anchor(dangling_draw_in, Some(static_r0))
                .expect("dangling draw-in spec");
        assert_eq!(
            anchor_dangling,
            RestAnchor::Start,
            "dangling href opacity track must not mask displaced freeze end"
        );

        // R23-13: Fractional `repeatCount="0.5"` on `values="0;10;0"` freezes at `x=10` (displaced from `x=0`).
        let frac_freeze = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect x="0" width="4" height="4"><animate attributeName="x" values="0;10;0" dur="2s" repeatCount="0.5" fill="freeze"/></rect></svg>"#;
        let static_frac = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect x="0" width="4" height="4"/></svg>"#;
        let (_, anchor_frac) =
            inspect_svg_animation_with_anchor(frac_freeze, Some(static_frac)).expect("frac spec");
        assert_eq!(
            anchor_frac,
            RestAnchor::Start,
            "repeatCount=0.5 on 0;10;0 freezes at 10 != 0 -> RestAnchor::Start"
        );

        // R23-14: `animation-duration: 2s !important` beats later normal `animation: fade 1s linear`.
        let imp_dur = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation-duration:2s !important; animation:fade 1s linear; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(imp_dur, 0.5, None).contains(r#"opacity="0.25""#),
            "!important animation-duration: 2s must beat later animation shorthand -> opacity 0.25 at 0.5s"
        );

        // R23-15: Omitted name in shorthand (`animation: 1s linear, fade 2s linear`) preserves slot 0.
        let omitted_name_slot = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation: 1s linear, fade 2s linear; animation-duration: 1s, 2s; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(omitted_name_slot, 0.5, None).contains(r#"opacity="0.25""#),
            "omitted animation-name in slot 0 must preserve slot 1 (2s) -> opacity 0.25 at 0.5s"
        );

        // R23-16: Omitted CSS `animation-duration` and explicit `0s` must not invent 1s / 50ms animation.
        let default_zero_dur = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation-name: fade; animation-fill-mode: forwards; animation-timing-function: linear; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(default_zero_dur, 0.5, None).contains(r#"opacity="1""#),
            "omitted animation-duration defaults to 0s -> frozen opacity=1 at 0.5s"
        );
        let explicit_zero_dur = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation: fade 0s linear forwards; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(explicit_zero_dur, 0.025, None).contains(r#"opacity="1""#),
            "explicit 0s animation-duration must freeze immediately -> opacity=1 at 25ms"
        );

        // R23-17: `steps(2, jump-both)` uses 3 jumps (1/3 at 0.25s) and `steps(2, jump-none)` uses 1 jump (1 at 0.5s).
        let steps_both = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation: fade 1s steps(2, jump-both) forwards; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(steps_both, 0.25, None).contains(r#"opacity="0.333""#),
            "steps(2, jump-both) at 0.25s must be 1/3 (0.333)"
        );
        let steps_none = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation: fade 1s steps(2, jump-none) forwards; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(steps_none, 0.25, None).contains(r#"opacity="0""#),
            "steps(2, jump-none) at 0.25s must be 0"
        );
        assert!(
            sample_svg_at(steps_none, 0.5, None).contains(r#"opacity="1""#),
            "steps(2, jump-none) at 0.5s must be 1"
        );

        // R23-18: CSS keyframe `to { transform: none }` must clear XML `transform="scale(2)"` to identity.
        let tf_none = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes shrink { from { transform:scale(2) } to { transform:none } }</style><rect width="4" height="4" transform="scale(2)" style="animation:shrink 1s linear forwards"/></svg>"#;
        let sampled_tf_none = sample_svg_at(tf_none, 1.0, None);
        assert!(
            !sampled_tf_none.contains("scale(2)"),
            "transform:none frozen end must clear XML transform=scale(2): {sampled_tf_none}"
        );

        // R23-19: XML `transform="rotate(90 12 12)"` implicit 0% stop must preserve (12, 12) pivot.
        let xml_pivot = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes spin { to { transform:rotate(180deg) } }</style><rect x="11" y="8" width="2" height="4" transform="rotate(90 12 12)" style="animation:spin 1s linear"/></svg>"#;
        let sampled_pivot = sample_svg_at(xml_pivot, 0.0, None);
        assert!(
            sampled_pivot.contains("rotate(90 12 12)"),
            "implicit 0% stop must preserve XML rotate(90 12 12) pivot: {sampled_pivot}"
        );

        // R23-20: CSS percentage translations resolve against `transform-box` (`view-box` / `fill-box`).
        let pct_vb = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes move { from { transform:translateX(0%) } to { transform:translateX(100%) } } rect { animation:move 1s linear; transform-box:view-box }</style><rect width="4" height="4"/></svg>"#;
        let sampled_pct_vb = sample_svg_at(pct_vb, 0.5, None);
        assert!(
            sampled_pct_vb.contains("translate(12 0)"),
            "50% translateX with transform-box:view-box (24) must yield translate(12 0): {sampled_pct_vb}"
        );
        let pct_fb = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes move { from { transform:translateX(0%) } to { transform:translateX(100%) } } rect { animation:move 1s linear; transform-box:fill-box }</style><rect width="4" height="4"/></svg>"#;
        let sampled_pct_fb = sample_svg_at(pct_fb, 0.5, None);
        assert!(
            sampled_pct_fb.contains("translate(2 0)"),
            "50% translateX with transform-box:fill-box (4) must yield translate(2 0): {sampled_pct_fb}"
        );
    }

    #[test]
    fn round24_motion_freeze_restart_units_steps_matrix_and_boxes() {
        // R24-01: Frozen `<animateMotion fill="freeze"/>` must NOT panic in `inspect_svg_animation_with_anchor`
        // and must classify as `RestAnchor::Start` when static SVG keeps the unshifted circle.
        let frozen_motion = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="4" cy="12" r="2"><animateMotion path="M0 0L12 0" dur="1s" fill="freeze"/></circle></svg>"#;
        let static_motion = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="4" cy="12" r="2"/></svg>"#;
        let (_, anchor_motion) =
            inspect_svg_animation_with_anchor(frozen_motion, Some(static_motion))
                .expect("frozen animateMotion spec");
        assert_eq!(
            anchor_motion,
            RestAnchor::Start,
            "frozen animateMotion displaced from static pose must select RestAnchor::Start"
        );

        // R24-04: Cyclic syncbase with `restart="never"` must not loop past the first interval.
        let cyclic_never = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0"><animate id="a" attributeName="x" values="0;10" dur="1s" begin="0s;a.end+1s" restart="never"/></rect></svg>"#;
        let spec_never = inspect_svg_animation(cyclic_never).expect("restart=never spec");
        assert!(
            !spec_never.loops(),
            "restart=never must prevent cyclic syncbase from looping"
        );
        assert!(
            sample_svg_at(cyclic_never, 2.5, None).contains(r#"x="0""#),
            "restart=never must stay reverted at x=0 after first interval ends"
        );

        // R24-05: 1025 explicit begin instances must propagate consistently to syncbase dependents.
        let begins_1025: String = (0..=1024)
            .map(|i| format!("{}s", i as f32 / 32.0))
            .collect::<Vec<_>>()
            .join(";");
        let many_1025 = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" opacity="0"><animate id="a" attributeName="x" values="0;1" dur="0.015625s" begin="{begins_1025}"/><animate attributeName="opacity" values="0;1" dur="0.015625s" begin="a.end"/></rect></svg>"#
        );
        assert!(
            sample_svg_at(&many_1025, 32.023_438, None).contains(r#"opacity="0.5""#),
            "1025th instance end must propagate to dependent opacity animation"
        );

        // R24-06: Uppercase CSS time units (`2S`, `2000MS`) must parse case-insensitively.
        let upper_unit = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 2S linear forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(upper_unit, 0.5, None).contains(r#"opacity="0.25""#),
            "2S duration must yield opacity=0.25 at 0.5s"
        );
        let upper_ms = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation-name:fade; animation-duration:2000MS; animation-timing-function:linear; }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(upper_ms, 0.5, None).contains(r#"opacity="0.25""#),
            "2000MS duration must yield opacity=0.25 at 0.5s"
        );

        // R24-07: `steps(2, jump-both)` / `steps(2, jump-start)` must execute their initial jump at `t = 0.0`.
        let steps_both_t0 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 1s steps(2, jump-both) forwards }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(steps_both_t0, 0.0, None).contains(r#"opacity="0.333""#),
            "steps(2, jump-both) at t=0.0 must execute initial jump -> 1/3 (0.333)"
        );
        let steps_end_t0 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 1s steps(2, jump-end) forwards }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            sample_svg_at(steps_end_t0, 0.0, None).contains(r#"opacity="0""#),
            "steps(2, jump-end) at t=0.0 must remain 0"
        );

        // R24-08: `matrix(1,0,0,1,10,0)` -> `none` interpolates against identity `matrix(1,0,0,1,0,0)`.
        let matrix_to_none = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes move { from { transform:matrix(1,0,0,1,10,0) } to { transform:none } } rect { animation:move 1s linear forwards }</style><rect width="4" height="4"/></svg>"#;
        let sampled_mat = sample_svg_at(matrix_to_none, 0.5, None);
        assert!(
            sampled_mat.contains("matrix(1 0 0 1 5 0)"),
            "matrix -> none at 0.5s must keep unit scale (1,0,0,1,5,0): {sampled_mat}"
        );

        // R24-09A: Nested `<svg viewBox="0 0 20 20">` must supply its own viewport for `transform-box: view-box`.
        let nested_vb = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move { from { transform:translateX(0%) } to { transform:translateX(100%) } } rect { animation:move 1s linear; transform-box:view-box }</style><svg width="20" height="20" viewBox="0 0 20 20"><rect width="4" height="4"/></svg></svg>"#;
        let sampled_nested_vb = sample_svg_at(nested_vb, 0.5, None);
        assert!(
            sampled_nested_vb.contains("translate(10 0)"),
            "50% translateX inside nested 20x20 svg must yield translate(10 0): {sampled_nested_vb}"
        );

        // R24-09B: `transform-box: stroke-box` on circle r=4 stroke-width=4 (width 12) -> 50% = translate(6 0).
        let stroke_box_pct = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes move { from { transform:translateX(0%) } to { transform:translateX(100%) } }</style><circle cx="12" cy="12" r="4" stroke="black" stroke-width="4" style="animation:move 1s linear;transform-box:stroke-box"/></svg>"#;
        let sampled_sb = sample_svg_at(stroke_box_pct, 0.5, None);
        assert!(
            sampled_sb.contains("translate(6 0)"),
            "50% translateX with stroke-box (fill 8 + stroke 4 = 12) must yield translate(6 0): {sampled_sb}"
        );
    }

    #[test]
    fn round25_utf8_names_steps_overflow_syncbase_precision_and_line_stroke_box() {
        // R25-01: Non-ASCII animation name ending in ASCII `s` must NOT panic on UTF-8 slicing.
        let utf8_name = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes 淡s { from { opacity:0 } to { opacity:1 } } rect { animation:淡s 1s linear }</style><rect width="12" height="12"/></svg>"#;
        assert!(inspect_svg_animation(utf8_name).is_some());
        assert!(
            sample_svg_at(utf8_name, 0.5, None).contains(r#"opacity="0.5""#),
            "non-ASCII keyframe name 淡s must animate cleanly without UTF-8 panic"
        );

        // R25-02: `steps(2147483647, jump-both)` must NOT overflow `i32` or panic.
        let big_steps = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 1s steps(2147483647, jump-both) forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(big_steps, 0.5, None).contains(r#"opacity="0.5""#),
            "large steps(i32::MAX, jump-both) must evaluate cleanly without integer overflow"
        );

        // R25-03: Multi-track syncbase where `b` has `restart="never"` still propagates `a`'s 2nd interval to downstream `opacity`.
        let sync_never = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" x="0" y="0" opacity="0"><animate id="a" attributeName="x" values="0;10" dur="1s" begin="0s;b.end"/><animate id="b" attributeName="y" values="0;10" dur="1s" begin="a.end" restart="never"/><animate attributeName="opacity" values="0;1" dur="1s" begin="a.end"/></rect></svg>"#;
        let spec_sync = inspect_svg_animation(sync_never).expect("sync_never spec");
        assert!(
            (spec_sync.duration_ms() - 4_000.0).abs() < 1.0,
            "total duration must reach 4000ms (2nd opacity interval [3,4]), got {}",
            spec_sync.duration_ms()
        );
        assert!(
            sample_svg_at(sync_never, 3.5, None).contains(r#"opacity="0.5""#),
            "downstream opacity must fire on a's 2nd end at 3s -> 0.5 at 3.5s"
        );

        // R25-04: Delayed short animation (`begin="10s" dur="0.02s" fill="freeze"`) must not lose precision and freeze at 0.
        let delayed_short = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4" opacity="0"><animate attributeName="opacity" values="0;1" begin="10s" dur="0.02s" fill="freeze"/></rect></svg>"#;
        assert!(
            sample_svg_at(delayed_short, 10.1, None).contains(r#"opacity="1""#),
            "delayed short freeze animation must freeze at opacity=1 without f32 cancellation"
        );

        // R25-05: Horizontal `<line stroke-linecap="butt"/>` stroke-box does not expand along X (`left center` = `(4, 12)`).
        let butt_line = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes spin { from { transform:rotate(0deg) } to { transform:rotate(180deg) } } line { animation:spin 1s linear; transform-box:stroke-box; transform-origin:left center }</style><line x1="4" y1="12" x2="12" y2="12" stroke="black" stroke-width="4" stroke-linecap="butt"/></svg>"#;
        let sampled_butt = sample_svg_at(butt_line, 0.5, None);
        assert!(
            sampled_butt.contains("translate(4 12) rotate(90) translate(-4 -12)"),
            "butt-capped horizontal line stroke-box left center must be (4, 12): {sampled_butt}"
        );
        let square_line = butt_line.replace(r#"stroke-linecap="butt""#, r#"stroke-linecap="square""#);
        let sampled_square = sample_svg_at(&square_line, 0.5, None);
        assert!(
            sampled_square.contains("translate(2 12) rotate(90) translate(-2 -12)"),
            "square-capped horizontal line stroke-box left center must be (2, 12): {sampled_square}"
        );
    }

    #[test]
    fn round26_steps_boundary_smil_repeat_end_line_pct_and_pathlength_var() {
        // R26-02: `steps(10, jump-end)` over `10s` at exact `7.0s` must yield `0.7` (not `0.6`).
        let steps_10 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 10s steps(10, jump-end) forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(steps_10, 6.99, None).contains(r#"opacity="0.6""#));
        assert!(sample_svg_at(steps_10, 7.0, None).contains(r#"opacity="0.7""#));
        assert!(sample_svg_at(steps_10, 7.01, None).contains(r#"opacity="0.7""#));

        // R26-03: `dur="0.1s" repeatCount="10" fill="remove"` ends cleanly at `1.0s` (opacity reverts to 0).
        let rep10 = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="12" height="12" opacity="0"><animate attributeName="opacity" values="1;1" dur="0.1s" repeatCount="10" fill="remove"/></rect></svg>"#;
        assert!(sample_svg_at(rep10, 0.99, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(rep10, 1.0, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(rep10, 1.01, None).contains(r#"opacity="0""#));

        // R26-04: Percentage `<line x1="25%" x2="75%" y1="50%" y2="50%">` stroke-box resolves against viewBox (24x24 -> x=[6,18], y=12).
        let pct_line = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes spin { from { transform:rotate(0deg) } to { transform:rotate(180deg) } } line { animation:spin 1s linear; transform-box:stroke-box; transform-origin:left center; }</style><line x1="25%" x2="75%" y1="50%" y2="50%" stroke="black" stroke-width="4" stroke-linecap="butt"/></svg>"#;
        let sampled_pct_line = sample_svg_at(pct_line, 0.5, None);
        assert!(
            sampled_pct_line.contains("translate(6 12) rotate(90) translate(-6 -12)"),
            "percentage butt-capped line stroke-box left center must be (6, 12): {sampled_pct_line}"
        );
        let pct_square = pct_line.replace(r#"stroke-linecap="butt""#, r#"stroke-linecap="square""#);
        let sampled_pct_sq = sample_svg_at(&pct_square, 0.5, None);
        assert!(
            sampled_pct_sq.contains("translate(4 12) rotate(90) translate(-4 -12)"),
            "percentage square-capped line stroke-box left center must be (4, 12): {sampled_pct_sq}"
        );

        // R26-07: `pathLength="1"` with `stroke-dasharray="var(--dash, 0.5 0.5)"` under `color=None` must resolve var()
        // and scale to `10 10` (path length 20), and bare unresolvable `var(--missing)` must preserve `pathLength="1"`.
        let pl_var = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="red" fill="none" pathLength="1" stroke-dasharray="var(--dash, 0.5 0.5)"><animate attributeName="opacity" values="1;0.5" dur="1s"/></path></svg>"#;
        let sampled_pl_var = sample_svg_at(pl_var, 0.5, None);
        assert!(
            sampled_pl_var.contains(r#"stroke-dasharray="10 10""#)
                && !sampled_pl_var.contains("pathLength="),
            "var(--dash, 0.5 0.5) must resolve and scale by 20 to 10 10: {sampled_pl_var}"
        );
        let pl_bare_var = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="red" fill="none" pathLength="1" stroke-dasharray="var(--missing)"><animate attributeName="opacity" values="1;0.5" dur="1s"/></path></svg>"#;
        let sampled_pl_bare = sample_svg_at(pl_bare_var, 0.5, None);
        assert!(
            sampled_pl_bare.contains(r#"pathLength="1""#),
            "unscalable bare var(--missing) dash must preserve pathLength=1: {sampled_pl_bare}"
        );
    }

    #[test]
    fn round27_precision_overrides_and_static_pathlength_dashes() {
        // R27-02: `steps(100, jump-end)` over `25s` at exact `7.25s` must yield `0.29` (not `0.28`).
        let steps_100 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 25s steps(100, jump-end) forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(steps_100, 7.249, None).contains(r#"opacity="0.28""#));
        assert!(sample_svg_at(steps_100, 7.25, None).contains(r#"opacity="0.29""#));
        assert!(sample_svg_at(steps_100, 7.251, None).contains(r#"opacity="0.29""#));

        // R27-03: Intermediate percentage keyframe (`20%` over `5s` with `step-end`) switches at exact `1.0s`.
        let kf_20 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes show { 0% { opacity:0 } 20% { opacity:1 } 100% { opacity:1 } } rect { animation:show 5s step-end forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(kf_20, 0.999, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(kf_20, 1.0, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(kf_20, 1.001, None).contains(r#"opacity="1""#));
        // Also verify non-binary-exact timestamp `0.7s` against `70%` over `1s`.
        let kf_70 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes show { 0% { opacity:0 } 70% { opacity:1 } 100% { opacity:1 } } rect { animation:show 1s step-end forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(kf_70, 0.699, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(kf_70, 0.7, None).contains(r#"opacity="1""#));

        // R27-04: SMIL single-shot `dur="0.7s" fill="remove"` reverts to base `opacity="0"` at `0.7s`.
        let smil_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="12" height="12" opacity="0"><animate attributeName="opacity" values="1;1" dur="0.7s" fill="remove"/></rect></svg>"#;
        assert!(sample_svg_at(smil_07, 0.69, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(smil_07, 0.7, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(smil_07, 0.71, None).contains(r#"opacity="0""#));

        // R27-05: CSS finite repeat `0.1s linear 10` (no `forwards`) reverts to base `opacity="0"` at `1.0s`.
        let css_rep10 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes show { from { opacity:1 } to { opacity:1 } } rect { animation:show 0.1s linear 10 }</style><rect width="12" height="12" opacity="0"/></svg>"#;
        assert!(sample_svg_at(css_rep10, 0.99, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(css_rep10, 1.0, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(css_rep10, 1.01, None).contains(r#"opacity="0""#));
        let css_rep10_fwd = css_rep10.replace("0.1s linear 10", "0.1s linear 10 forwards");
        assert!(sample_svg_at(&css_rep10_fwd, 1.0, None).contains(r#"opacity="1""#));

        // R27-06: Active SMIL `<set attributeName="stroke-linecap" to="butt"/>` updates `stroke-box` rotation pivot to `(6, 12)`.
        let cap_anim = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes spin { from { transform:rotate(0deg) } to { transform:rotate(180deg) } } line { animation:spin 1s linear; transform-box:stroke-box; transform-origin:left center; }</style><line x1="6" x2="18" y1="12" y2="12" stroke="black" stroke-width="4" stroke-linecap="square"><set attributeName="stroke-linecap" to="butt" begin="0s" dur="1s"/></line></svg>"#;
        let sampled_cap_butt = sample_svg_at(cap_anim, 0.5, None);
        assert!(
            sampled_cap_butt.contains(r#"stroke-linecap="butt""#)
                && sampled_cap_butt.contains("translate(6 12) rotate(90) translate(-6 -12)"),
            "active butt linecap must pivot at (6, 12): {sampled_cap_butt}"
        );
        let cap_to_sq = cap_anim
            .replace(r#"stroke-linecap="square""#, r#"stroke-linecap="butt""#)
            .replace(r#"to="butt""#, r#"to="square""#);
        let sampled_cap_sq = sample_svg_at(&cap_to_sq, 0.5, None);
        assert!(
            sampled_cap_sq.contains(r#"stroke-linecap="square""#)
                && sampled_cap_sq.contains("translate(4 12) rotate(90) translate(-4 -12)"),
            "active square linecap must pivot at (4, 12): {sampled_cap_sq}"
        );

        // R27-09: `0.375pt` converts to `0.5px` and scales by 20 to `10 10` in both animated and static paths,
        // while unscalable `var(--missing)` preserves `pathLength="1"` through static `resolve_path_length_dashes`.
        let pl_pt = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="red" fill="none" pathLength="1" stroke-dasharray="0.375pt 0.375pt"><animate attributeName="opacity" values="1;0.5" dur="1s"/></path></svg>"#;
        let sampled_pt = sample_svg_at(pl_pt, 0.5, None);
        assert!(
            sampled_pt.contains(r#"stroke-dasharray="10 10""#)
                && !sampled_pt.contains("pathLength="),
            "0.375pt dasharray must scale to 10 10: {sampled_pt}"
        );
        let static_pt = resolve_path_length_dashes(&sampled_pt);
        assert!(
            static_pt.contains(r#"stroke-dasharray="10 10""#) && !static_pt.contains("pathLength="),
            "static pass on 0.375pt must preserve 10 10: {static_pt}"
        );
        let raw_static_pt = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="red" fill="none" pathLength="1" stroke-dasharray="0.375pt 0.375pt"/></svg>"#;
        let resolved_static_pt = resolve_path_length_dashes(raw_static_pt);
        assert!(
            resolved_static_pt.contains(r#"stroke-dasharray="10 10""#)
                && !resolved_static_pt.contains("pathLength="),
            "direct static resolve_path_length_dashes on 0.375pt must output 10 10: {resolved_static_pt}"
        );
        let pl_missing = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" stroke="red" fill="none" pathLength="1" stroke-dasharray="var(--missing)"><animate attributeName="opacity" values="1;0.5" dur="1s"/></path></svg>"#;
        let after_anim = sample_svg_at(pl_missing, 0.5, None);
        let after_static = resolve_path_length_dashes(&after_anim);
        assert!(
            after_static.contains(r#"pathLength="1""#)
                && after_static.contains(r#"stroke-dasharray="var(--missing)""#),
            "static pass after sample_svg_at must keep pathLength=1 for var(--missing): {after_static}"
        );
    }

    #[test]
    fn round28_delay_repeat_boundaries_close_keyframes_and_important_stroke_box() {
        // R28-02: Positive CSS delay `0.7s` must activate at exact `0.7f32` (and in `sample_svg_frames` frame 0).
        let css_delay_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes show { from { opacity:1 } to { opacity:1 } } rect { animation:show 1s linear 0.7s infinite }</style><rect width="12" height="12" opacity="0"/></svg>"#;
        assert!(sample_svg_at(css_delay_07, 0.699, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(css_delay_07, 0.7, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(css_delay_07, 0.701, None).contains(r#"opacity="1""#));
        let frames = sample_svg_frames(css_delay_07, 36, None);
        assert!(
            frames[0].contains(r#"opacity="1""#),
            "steady-loop frame 0 at 0.7s offset must be active: {}",
            frames[0]
        );

        // R28-03: Repeating SMIL and CSS `dur="0.7s"` must wrap cleanly to cycle 2 (`opacity="0"`) at exact `0.7s`.
        let smil_rep_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="12" height="12"><animate attributeName="opacity" values="0;1" dur="0.7s" repeatCount="indefinite"/></rect></svg>"#;
        assert!(sample_svg_at(smil_rep_07, 0.7, None).contains(r#"opacity="0""#));
        let smil_rep2_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="12" height="12" opacity="0.25"><animate attributeName="opacity" values="0;1" dur="0.7s" repeatCount="2" fill="remove"/></rect></svg>"#;
        assert!(sample_svg_at(smil_rep2_07, 0.7, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(smil_rep2_07, 1.4, None).contains(r#"opacity="0.25""#));
        let css_rep_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.7s linear infinite }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(css_rep_07, 0.7, None).contains(r#"opacity="0""#));
        let css_alt_07 = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.7s linear infinite alternate }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(css_alt_07, 0.7, None).contains(r#"opacity="1""#));

        // R28-04: Distinct close keyframes `25%` and `25.01%` must NOT merge.
        let flash_kf = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes flash { 0% { opacity:0 } 25% { opacity:0 } 25.01% { opacity:1 } 100% { opacity:1 } } rect { animation:flash 4s linear forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(flash_kf, 0.5, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(flash_kf, 1.0, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(flash_kf, 1.0005, None).contains(r#"opacity="1""#));
        assert!(sample_svg_at(flash_kf, 1.1, None).contains(r#"opacity="1""#));

        // R28-05: `!important` inline `stroke-width:2px !important` must reject animated `stroke-width:10px`
        // BEFORE computing `transform-box:stroke-box` percentage translation (`2 + (100 - 2) * 0.5 = 51`).
        let imp_sw = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { stroke-width:10px; transform:translateX(2px) } to { stroke-width:10px; transform:translateX(100%) } } rect { animation:move 1s linear forwards; transform-box:stroke-box; }</style><rect x="10" y="10" width="98" height="20" stroke="black" style="stroke-width:2px !important"/></svg>"#;
        let sampled_imp = sample_svg_at(imp_sw, 0.5, None);
        assert!(
            sampled_imp.contains("translate(51 0)"),
            "!important stroke-width=2px must yield stroke-box width 100 -> translate(51 0): {sampled_imp}"
        );
        let non_imp_sw = imp_sw.replace("stroke-width:2px !important", "stroke-width:2px");
        let sampled_non_imp = sample_svg_at(&non_imp_sw, 0.5, None);
        assert!(
            sampled_non_imp.contains("translate(55 0)"),
            "normal inline stroke-width=2px is overridden by 10px -> width 108 -> translate(55 0): {sampled_non_imp}"
        );
    }

    #[test]
    fn round29_multi_anim_order_abs_units_delayed_steps_and_tiny_dur_overflow() {
        // R29-05: Independent `move, widen` vs `widen, move` must yield identical `translate(51 0)`.
        let move_then_widen = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } @keyframes widen { from { stroke-width:10px } to { stroke-width:10px } } rect { animation:move 1s linear forwards, widen 1s linear forwards; transform-box:stroke-box; }</style><rect x="10" y="10" width="90" height="20" stroke="black" stroke-width="2"/></svg>"#;
        let widen_then_move = move_then_widen.replace(
            "move 1s linear forwards, widen 1s linear forwards",
            "widen 1s linear forwards, move 1s linear forwards",
        );
        let s1 = sample_svg_at(move_then_widen, 0.5, None);
        let s2 = sample_svg_at(&widen_then_move, 0.5, None);
        assert!(s1.contains("translate(51 0)"), "move, widen must get 51: {s1}");
        assert!(s2.contains("translate(51 0)"), "widen, move must get 51: {s2}");

        // R29-06: CSS absolute length `stroke-width="1pc"` (=16px) and `12pt` (=16px) in `stroke-box`.
        let sw_1pc = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } rect { animation:move 1s linear forwards; transform-box:stroke-box; }</style><rect x="10" y="10" width="84" height="20" stroke="black" stroke-width="1pc"/></svg>"#;
        let sw_12pt = sw_1pc.replace("1pc", "12pt");
        assert!(
            sample_svg_at(sw_1pc, 0.5, None).contains("translate(51 0)"),
            "1pc = 16px -> width 100 -> translate(51 0)"
        );
        assert!(
            sample_svg_at(&sw_12pt, 0.5, None).contains("translate(51 0)"),
            "12pt = 16px -> width 100 -> translate(51 0)"
        );

        // R29-07: Delayed `0.2s steps(2, end) 1.3s forwards` must jump to `0.5` at exact `1.4s`.
        let delayed_steps = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.2s steps(2,end) 1.3s forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(!sample_svg_at(delayed_steps, 1.299, None).contains("opacity="));
        assert!(sample_svg_at(delayed_steps, 1.3, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(delayed_steps, 1.399, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(delayed_steps, 1.4, None).contains(r#"opacity="0.5""#));
        assert!(sample_svg_at(delayed_steps, 1.401, None).contains(r#"opacity="0.5""#));
        assert!(sample_svg_at(delayed_steps, 1.5, None).contains(r#"opacity="1""#));

        // R29-08: Sub-attosecond duration `1e-20s` repeating animation must never panic with i64 overflow.
        let tiny_css = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.00000000000000000001s linear infinite alternate }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(tiny_css, 1.0, None).contains("opacity="));
        let tiny_smil = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="12" height="12"><animate attributeName="opacity" values="0;1" dur="0.00000000000000000001s" repeatCount="indefinite"/></rect></svg>"#;
        assert!(sample_svg_at(tiny_smil, 1.0, None).contains("opacity="));
    }

    #[test]
    fn round30_inherited_stroke_abs_geom_long_delay_steps_and_sub_ulp_start() {
        // R30-06: Ancestor `<g>` animating `stroke-width:10px` must propagate to descendant `stroke-box`.
        let parent_widen = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes widen { from { stroke-width:10px } to { stroke-width:10px } } @keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:widen 1s linear forwards } rect { animation:move 1s linear forwards; transform-box:stroke-box; }</style><g stroke="black" stroke-width="2"><rect x="10" y="10" width="90" height="20"/></g></svg>"#;
        assert!(
            sample_svg_at(parent_widen, 0.5, None).contains("translate(51 0)"),
            "child inherits parent's animated stroke-width=10px -> width 100 -> 51"
        );
        let child_explicit = parent_widen.replace(
            r#"width="90" height="20"/>"#,
            r#"width="90" height="20" stroke-width="2px"/>"#,
        );
        assert!(
            sample_svg_at(&child_explicit, 0.5, None).contains("translate(47 0)"),
            "explicit child stroke-width=2px overrides parent -> width 92 -> 47"
        );
        let child_inherit = parent_widen.replace(
            r#"width="90" height="20"/>"#,
            r#"width="90" height="20" style="stroke-width:inherit"/>"#,
        );
        assert!(
            sample_svg_at(&child_inherit, 0.5, None).contains("translate(51 0)"),
            "explicit child stroke-width:inherit gets parent animated 10px -> 51"
        );

        // R30-07: `fill-box` geometry `width="75pt"` (=100px) and `6.25pc` (=100px) must convert absolute units.
        let rect_75pt = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } rect { animation:move 1s linear forwards; transform-box:fill-box; }</style><rect width="75pt" height="20" fill="blue"/></svg>"#;
        let rect_625pc = rect_75pt.replace("75pt", "6.25pc");
        assert!(
            sample_svg_at(rect_75pt, 0.5, None).contains("translate(51 0)"),
            "75pt = 100px -> translate(51 0)"
        );
        assert!(
            sample_svg_at(&rect_625pc, 0.5, None).contains("translate(51 0)"),
            "6.25pc = 100px -> translate(51 0)"
        );

        // R30-08: Long-delayed `0.1s steps(10, end) 64.09s forwards` jumps at exact `64.1s` without `1e-4` cutoff.
        let long_delay_steps = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.1s steps(10,end) 64.09s forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(sample_svg_at(long_delay_steps, 64.09, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(long_delay_steps, 64.099, None).contains(r#"opacity="0""#));
        assert!(sample_svg_at(long_delay_steps, 64.1, None).contains(r#"opacity="0.1""#));
        assert!(sample_svg_at(long_delay_steps, 64.101, None).contains(r#"opacity="0.1""#));
        assert!(sample_svg_at(long_delay_steps, 64.11, None).contains(r#"opacity="0.2""#));
        assert!(sample_svg_at(long_delay_steps, 64.19, None).contains(r#"opacity="1""#));

        // R30-09: Sub-ULP repeating animation `0.00000001s linear 1s infinite` at exact `1.0s` stays at start (`0`),
        // not end (`1`), and `reverse` stays at `1`.
        let sub_ulp = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.00000001s linear 1s infinite }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(sub_ulp, 1.0, None).contains(r#"opacity="0""#),
            "exact start time 1.0s must sample initial opacity=0, not end=1"
        );
        let sub_ulp_rev = sub_ulp.replace("1s infinite", "1s infinite reverse");
        assert!(
            sample_svg_at(&sub_ulp_rev, 1.0, None).contains(r#"opacity="1""#),
            "exact start time 1.0s with reverse must sample initial opacity=1"
        );
    }

    #[test]
    fn round31_container_stroke_and_animated_fill_box_f64_sub_ulp_and_at_rules() {
        // R31-04: Container `<g>` `transform-box: stroke-box` must aggregate child shapes' own stroke
        // (and child overrides of parent stroke) rather than checking only `<g>` itself.
        let child_stroke_g = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; }</style><g><rect x="10" y="10" width="90" height="20" stroke="black" stroke-width="10"/></g></svg>"#;
        assert!(
            sample_svg_at(child_stroke_g, 0.5, None).contains("translate(51 0)"),
            "R31-04: <g> stroke-box must include child rect stroke (width 100 -> translate 51)"
        );
        let parent_stroke_g = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; }</style><g stroke="black" stroke-width="10"><rect x="10" y="10" width="90" height="20"/></g></svg>"#;
        assert!(
            sample_svg_at(parent_stroke_g, 0.5, None).contains("translate(51 0)"),
            "R31-04: <g stroke=...> must not double-inflate child rect stroke"
        );
        let child_disables_stroke = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; }</style><g stroke="black" stroke-width="10"><rect x="10" y="10" width="90" height="20" stroke="none"/></g></svg>"#;
        assert!(
            sample_svg_at(child_disables_stroke, 0.5, None).contains("translate(46 0)"),
            "R31-04: child stroke=none disables stroke inflation (width 90 -> translate 46)"
        );

        // R31-05: Container `<g>` `transform-box: fill-box` must reflect animated child geometry at `time`.
        let anim_child_g = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box; }</style><g><rect width="50" height="20" fill="blue"><animate attributeName="width" values="50;150" dur="1s" fill="freeze"/></rect></g></svg>"#;
        assert!(
            sample_svg_at(anim_child_g, 0.0, None).contains("translate(2 0)"),
            "R31-05 at 0.0s: translate(2 0)"
        );
        assert!(
            sample_svg_at(anim_child_g, 0.5, None).contains("translate(51 0)"),
            "R31-05 at 0.5s: child width=100 -> translate(51 0)"
        );
        assert!(
            sample_svg_at(anim_child_g, 1.0, None).contains("translate(150 0)"),
            "R31-05 at 1.0s: child width=150 -> translate(150 0)"
        );

        // R31-06: Sub-f64-ULP duration (`1e-20s` after `1s` delay) must stay at initial pose `0` at exact start `1.0s`,
        // and finish cleanly after start (`1.001s`).
        let sub_f64_forwards = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.00000000000000000001s linear 1s forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(sub_f64_forwards, 1.0, None).contains(r#"opacity="0""#),
            "R31-06: exact start 1.0s with dur=1e-20s must sample initial opacity=0"
        );
        assert!(
            sample_svg_at(sub_f64_forwards, 1.001, None).contains(r#"opacity="1""#),
            "R31-06: after end at 1.001s with forwards must sample final opacity=1"
        );
        let sub_f64_zero_delay = sub_f64_forwards.replace("1s forwards", "0s forwards");
        assert!(
            sample_svg_at(&sub_f64_zero_delay, 0.0, None).contains(r#"opacity="0""#),
            "R31-06: exact start 0.0s with dur=1e-20s must sample initial opacity=0"
        );
        let sub_f64_inf = sub_f64_forwards.replace("forwards", "infinite");
        assert!(
            sample_svg_at(&sub_f64_inf, 1.0, None).contains(r#"opacity="0""#),
            "R31-06: exact start 1.0s with infinite dur=1e-20s must sample initial opacity=0"
        );
        let sub_f64_rev = sub_f64_forwards.replace("forwards", "infinite reverse");
        assert!(
            sample_svg_at(&sub_f64_rev, 1.0, None).contains(r#"opacity="1""#),
            "R31-06: exact start 1.0s with infinite reverse dur=1e-20s must sample initial opacity=1"
        );

        // Self-review: `@charset` / `@namespace` `;`-terminated at-rules must not swallow following `@keyframes`.
        let with_charset = r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@charset "UTF-8"; @namespace svg "http://www.w3.org/2000/svg"; @keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 1s linear forwards }</style><rect width="12" height="12"/></svg>"#;
        assert!(
            sample_svg_at(with_charset, 0.5, None).contains(r#"opacity="0.5""#),
            "@charset/@namespace must not swallow following @keyframes"
        );
    }

    #[test]
    fn round32_display_none_use_rotated_circle_quoted_selectors_and_fractional_delay() {
        // R32-05: Container `fill-box` excludes `display: none` children (XML, inline, stylesheet)
        // while keeping `visibility: hidden` and `opacity: 0` children.
        for hidden_rect in [
            r#"<rect width="200" height="20" display="none"/>"#,
            r#"<rect width="200" height="20" style="display:none"/>"#,
            r#"<rect class="h" width="200" height="20"/>"#,
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move {{ from {{ transform:translateX(2px) }} to {{ transform:translateX(100%) }} }} .h {{ display:none }} g {{ animation:move 1s linear forwards; transform-box:fill-box; }}</style><g><rect width="100" height="20" fill="blue"/>{hidden_rect}</g></svg>"#
            );
            assert!(
                sample_svg_at(&svg, 0.5, None).contains("translate(51 0)"),
                "R32-05: display:none child must be excluded (width 100 -> translate 51)"
            );
        }
        let vis_hidden_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box; }</style><g><rect width="100" height="20" fill="blue"/><rect width="200" height="20" visibility="hidden"/></g></svg>"#;
        assert!(
            sample_svg_at(vis_hidden_svg, 0.5, None).contains("translate(101 0)"),
            "R32-05: visibility:hidden still contributes to fill-box (width 200 -> translate 101)"
        );

        // R32-06: Container `fill-box` resolves `<use href="#shape"/>`, `xlink:href`, offset `x`/`y`, and cycles safely.
        let use_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><rect id="shape" width="100" height="20" fill="blue"/></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box; }</style><g><use href="#shape"/></g></svg>"##;
        assert!(
            sample_svg_at(use_svg, 0.5, None).contains("translate(51 0)"),
            "R32-06: <use href=\"#shape\"/> width 100 -> translate(51 0)"
        );
        let two_uses = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><rect id="shape" width="50" height="20" fill="blue"/></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box; }</style><g><use href="#shape" x="0"/><use href="#shape" x="50"/></g></svg>"##;
        assert!(
            sample_svg_at(two_uses, 0.5, None).contains("translate(51 0)"),
            "R32-06: two <use> instances spanning [0, 100] -> translate(51 0)"
        );
        let cyclic_use = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } #root { animation:move 1s linear forwards; transform-box:fill-box; }</style><g id="root"><use href="#a"/></g></svg>"##;
        assert!(sample_svg_at(cyclic_use, 0.5, None).contains("translate("));

        // R32-07: Rotated circle inside `<g>` must project exact radius (width 100), not AABB corners (141.42).
        for deg in [0, 45, 90] {
            let rot_circle = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 160"><style>@keyframes move {{ from {{ transform:translateX(2px) }} to {{ transform:translateX(100%) }} }} g {{ animation:move 1s linear forwards; transform-box:fill-box; }}</style><g><circle cx="60" cy="60" r="50" fill="blue" transform="rotate({deg} 60 60)"/></g></svg>"#
            );
            assert!(
                sample_svg_at(&rot_circle, 0.5, None).contains("translate(51 0)"),
                "R32-07: circle rotated {deg}deg must keep width 100 -> translate(51 0)"
            );
        }

        // R32-08: Quoted `(` / `)` / `,` inside attribute selectors must not swallow subsequent selectors.
        for sel in [
            r#"[data-token="("], rect"#,
            r#"[data-token=")"], rect"#,
            r#"[data-token="a,b"], rect"#,
            r#":is(circle, path), rect"#,
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade {{ from {{ opacity:0 }} to {{ opacity:1 }} }} {sel} {{ animation:fade 1s linear forwards; }}</style><rect width="24" height="24"/></svg>"#
            );
            assert!(
                inspect_svg_animation(&svg).is_some(),
                "R32-08: animation must be detected for selector `{sel}`"
            );
            assert!(
                sample_svg_at(&svg, 0.5, None).contains(r#"opacity="0.5""#),
                "R32-08: selector `{sel}` must animate rect to opacity=0.5"
            );
        }

        // R32-09: Fractional f32-rounded delay (`1.1s`) with sub-ULP `1e-20s` or `1e-8s` duration
        // must stay at initial pose `0` at exact start `1.1_f32` and finish after start (`1.101_f32`).
        for dur in ["0.00000000000000000001s", "0.00000001s"] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@keyframes fade {{ from {{ opacity:0 }} to {{ opacity:1 }} }} rect {{ animation:fade {dur} linear 1.1s forwards; }}</style><rect width="12" height="12"/></svg>"#
            );
            assert!(
                sample_svg_at(&svg, 1.1_f32, None).contains(r#"opacity="0""#),
                "R32-09: delay=1.1s dur={dur} at t=1.1_f32 must sample initial opacity=0"
            );
            assert!(
                sample_svg_at(&svg, 1.101_f32, None).contains(r#"opacity="1""#),
                "R32-09: delay=1.1s dur={dur} at t=1.101_f32 must sample final opacity=1"
            );
        }
    }

    #[test]
    fn round33_comma_xml_tf_symbol_use_path_butt_escapes_smil_microsecond_and_frames() {
        // R33-08: Comma-separated XML `transform="translate(10 0),scale(2)"` inside `<g>` must preserve `scale(2)`.
        for tf in [
            "translate(10 0),scale(2)",
            "translate(10 0), scale(2)",
            "translate(10 0) scale(2)",
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move {{ from {{ transform:translateX(2px) }} to {{ transform:translateX(100%) }} }} g {{ animation:move 1s linear forwards; transform-box:fill-box }}</style><g><rect width="50" height="20" transform="{tf}"/></g></svg>"#
            );
            assert!(
                sample_svg_at(&svg, 0.5, None).contains("translate(51 0)"),
                "R33-08: `{tf}` must scale rect width to 100 -> translate(51 0)"
            );
        }

        // R33-09: `<use href="#s" width="240" height="100"/>` referencing `<symbol id="s" viewBox="0 0 24 10">`
        // must scale the symbol contents 10x to width 240 -> translate(121 0).
        let sym_use = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><symbol id="s" viewBox="0 0 24 10"><rect width="24" height="10"/></symbol></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><use href="#s" width="240" height="100"/></g></svg>"##;
        assert!(
            sample_svg_at(sym_use, 0.5, None).contains("translate(121 0)"),
            "R33-09: <use> on <symbol viewBox> must apply viewport scaling -> translate(121 0)"
        );

        // R33-10: Single straight open `<path>` with `stroke-linecap="butt"` must match `<line>` (width 100 -> 51).
        for path_d in ["M10 20H110", "M10 20L110 20"] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move {{ from {{ transform:translateX(2px) }} to {{ transform:translateX(100%) }} }} g {{ animation:move 1s linear forwards; transform-box:stroke-box }}</style><g><path d="{path_d}" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt"/></g></svg>"#
            );
            assert!(
                sample_svg_at(&svg, 0.5, None).contains("translate(51 0)"),
                "R33-10: butt-capped straight path `{path_d}` must have stroke-box width 100 -> translate(51 0)"
            );
        }
        let round_cap = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box }</style><g><path d="M10 20H110" fill="none" stroke="black" stroke-width="20" stroke-linecap="round"/></g></svg>"#;
        assert!(
            sample_svg_at(round_cap, 0.5, None).contains("translate(61 0)"),
            "R33-10 control: round-capped straight path expands ends to width 120 -> translate(61 0)"
        );

        // R33-11: Escaped CSS identifier chars (`\[`, `\(`, `\,`) outside quotes must not swallow subsequent selectors.
        for sel in [r#".unused\[token, rect"#, r#".unused\(token, rect"#, r#".a\,b, rect"#] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade {{ from {{ opacity:0 }} to {{ opacity:1 }} }} {sel} {{ animation:fade 1s linear forwards; }}</style><rect width="24" height="24"/></svg>"#
            );
            assert!(
                inspect_svg_animation(&svg).is_some()
                    && sample_svg_at(&svg, 0.5, None).contains(r#"opacity="0.5""#),
                "R33-11: escaped selector `{sel}` must not swallow rect animation"
            );
        }

        // R33-12: `strip_animation_css` must NOT split commas inside `[data-key="a,b"]` when stripping sibling selector.
        let sibling_comma = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes move { from { transform:translateX(0px) } to { transform:translateX(8px) } } [data-key="a,b"], rect { fill:blue }</style><rect width="12" height="12" style="animation:move 1s linear forwards"/><circle cx="36" cy="12" r="8" data-key="a,b"/></svg>"#;
        let sampled_comma = sample_svg_at(sibling_comma, 0.5, None);
        assert!(
            sampled_comma.contains(r#"[data-key="a,b"]"#)
                && !sampled_comma.contains(r#"[data-key="a, b"]"#),
            "R33-12: must preserve [data-key=\"a,b\"] verbatim: {sampled_comma}"
        );

        // R33-13: SMIL begin times separated by 50µs (`0s;0.00005s`) must not be deduplicated away.
        let micro_smil = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" begin="0s;0.00005s" dur="0.00004s" values="0;1"/></rect></svg>"#;
        assert!(
            sample_svg_at(micro_smil, 0.00007_f32, None).contains(r#"opacity="0.5""#),
            "R33-13: second 50µs SMIL interval must remain active at 70µs (opacity=0.5)"
        );

        // R33-14: Sub-microsecond truncated SMIL interval (`end="0.0000005s"`, `dur="1s"`, `fill="freeze"`)
        // must freeze at ~5e-7, NOT snap to 1.0.
        let trunc_smil = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" values="0;1" dur="1s" end="0.0000005s" fill="freeze"/></rect></svg>"#;
        let sampled_trunc = sample_svg_at(trunc_smil, 0.5, None);
        assert!(
            !sampled_trunc.contains(r#"opacity="1""#) && sampled_trunc.contains(r#"opacity="0""#),
            "R33-14: 0.5µs frozen progress must not snap to 1: {sampled_trunc}"
        );
        assert_eq!(frozen_iteration_progress(1.0), (0, 1.0));
        assert_eq!(frozen_iteration_progress(1.5), (1, 0.5));
        assert!((frozen_iteration_progress(0.0000005).1 - 0.0000005).abs() < 1e-12);

        // R33-15: Full frame sequence (`sample_svg_frames`) for `delay=1.1s, dur=1e-8s, forwards`
        // must preserve `opacity="0"` at start `1.1_f32` AND reach frozen `opacity="1"` on the final frame.
        let tiny_delayed = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 0.00000001s linear 1.1s forwards; }</style><rect width="24" height="24" opacity="0"/></svg>"#;
        assert!(sample_svg_at(tiny_delayed, 1.1_f32, None).contains(r#"opacity="0""#));
        let spec = inspect_svg_animation(tiny_delayed).expect("tiny delayed spec");
        let frames = sample_svg_frames(tiny_delayed, spec.frame_count, None);
        assert!(
            frames.first().unwrap().contains(r#"opacity="0""#),
            "R33-15 first frame must stay at opacity=0"
        );
        assert!(
            frames.last().unwrap().contains(r#"opacity="1""#),
            "R33-15 final frame must reach forwards opacity=1: {}",
            frames.last().unwrap()
        );
    }

    #[test]
    fn round34_style_attr_compensation_viewports_polylines_smil_and_roundtrip_end() {
        // R34-05: Shared static CSS transform rule with `rect[style] { display:none }` must
        // compensate `display:inline` when injecting inline style onto the animated rect.
        let r34_05 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes move { from { transform:translateX(0px) } to { transform:translateX(8px) } } rect { transform:translateX(0px) } #a { animation:move 1s linear forwards } rect[style] { display:none }</style><rect id="a" width="12" height="12" fill="blue"/><rect x="32" width="12" height="12" fill="red"/></svg>"##;
        let out_05 = sample_svg_at(r34_05, 0.5, None);
        assert!(
            out_05.contains("transform:matrix(1,0,0,1,4,0)") && out_05.contains("display:inline"),
            "R34-05: animated rect must stay visible via display:inline compensation: {out_05}"
        );
        // Control: non-animated rect must NOT get a `style` attribute.
        assert!(
            out_05.contains(r#"<rect x="32" width="12" height="12" fill="red"/>"#),
            "R34-05 control: static rect must keep no inline style: {out_05}"
        );

        // R34-06: `<use href="#s" width="240" height="100"/>` referencing `<svg id="s" width="48" height="20" viewBox="0 0 24 10">`
        // must scale by 10x ONCE (ref width = 240, midpoint = 121), NOT 10x * 2x = 480.
        let r34_06 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><svg id="s" width="48" height="20" viewBox="0 0 24 10"><rect width="24" height="10"/></svg></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><use href="#s" width="240" height="100"/></g></svg>"##;
        let out_06 = sample_svg_at(r34_06, 0.5, None);
        assert!(
            out_06.contains("translate(121 0)"),
            "R34-06: <use href=#svg> must not double-apply viewport scaling (expected 121): {out_06}"
        );

        // R34-07: `<symbol>` without `viewBox` instantiated via `<use width="60" height="40"/>`
        // must resolve child percentage dimensions against 60x40 (midpoint = (2 + 60)/2 = 31).
        let r34_07 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><defs><symbol id="s"><rect width="100%" height="100%"/></symbol></defs><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><use href="#s" width="60" height="40"/></g></svg>"##;
        let out_07 = sample_svg_at(r34_07, 0.5, None);
        assert!(
            out_07.contains("translate(31 0)"),
            "R34-07: viewBox-less <symbol> must use <use> viewport width 60 (expected 31): {out_07}"
        );

        // R34-08: Multi-point collinear `<polyline>` with `stroke-linecap="butt"` must match
        // `<line>` / `<path>` stroke-box width 100 (midpoint = 51), while bent polyline still inflates.
        let r34_08 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box }</style><g><polyline points="10,20 60,20 110,20" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt"/></g></svg>"#;
        let out_08 = sample_svg_at(r34_08, 0.5, None);
        assert!(
            out_08.contains("translate(51 0)"),
            "R34-08: collinear 3-point polyline butt stroke-box width must be 100 (expected 51): {out_08}"
        );
        let r34_08_bent = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box }</style><g><polyline points="10,20 60,40 110,20" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt"/></g></svg>"#;
        let out_08_bent = sample_svg_at(r34_08_bent, 0.5, None);
        assert!(
            out_08_bent.contains("translate(54.714 0)"),
            "R35-13: bent polyline butt stroke-box width is ~107.428 (expected 54.714): {out_08_bent}"
        );

        // R34-09: Explicit `end="1s;2s"` with `begin="0s;1.0000005s"` must NOT assign `1s` to the 2nd interval.
        let r34_09 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" begin="0s;1.0000005s" end="1s;2s" dur="1s" values="0;1"/></rect></svg>"#;
        let out_09 = sample_svg_at(r34_09, 1.5, None);
        assert!(
            out_09.contains(r#"opacity="0.5""#),
            "R34-09: 2nd interval must stay active at 1.5s with opacity=0.5: {out_09}"
        );

        // R34-10: `restart="whenNotActive"` with `begin="0s;0.9999995s"` and `dur="1s"` must ignore the 2nd begin.
        let r34_10 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" begin="0s;0.9999995s" dur="1s" values="0;1" restart="whenNotActive"/></rect></svg>"#;
        let out_10 = sample_svg_at(r34_10, 1.5, None);
        assert!(
            out_10.contains(r#"opacity="0""#),
            "R34-10: restart=whenNotActive must reject begin at 0.9999995s while [0,1) is active: {out_10}"
        );
        // Control: exact boundary `begin="0s;1s"` IS allowed to restart.
        let r34_10_ctrl = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" begin="0s;1s" dur="1s" values="0;1" restart="whenNotActive"/></rect></svg>"#;
        assert!(
            sample_svg_at(r34_10_ctrl, 1.5, None).contains(r#"opacity="0.5""#),
            "R34-10 control: begin at exact end 1s must restart"
        );

        // R34-11: Short finite `<set begin="1s" dur="0.00000001s"/>` without `fill="freeze"` must
        // restore base opacity `1` on the final sampled frame.
        let r34_11 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="1"><set attributeName="opacity" to="0" begin="1s" dur="0.00000001s"/></rect></svg>"#;
        let spec_11 = inspect_svg_animation(r34_11).expect("set spec");
        let frames_11 = sample_svg_frames(r34_11, spec_11.frame_count, None);
        assert!(
            frames_11.last().unwrap().contains(r#"opacity="1""#),
            "R34-11: final frame of non-frozen <set> must restore opacity=1: {}",
            frames_11.last().unwrap()
        );

        // R34-12: `1.50000763s` `step-end forwards` must survive `f32` ms round-trip and reach `opacity="1"`.
        let r34_12 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { animation:fade 1.50000763s step-end forwards; }</style><rect width="24" height="24" opacity="0"/></svg>"#;
        let spec_12 = inspect_svg_animation(r34_12).expect("step-end spec");
        let frames_12 = sample_svg_frames(r34_12, spec_12.frame_count, None);
        assert!(
            frames_12.first().unwrap().contains(r#"opacity="0""#)
                && frames_12.last().unwrap().contains(r#"opacity="1""#),
            "R34-12: step-end forwards final frame must reach opacity=1: {}",
            frames_12.last().unwrap()
        );

        // Self-review: `:first-child` CSS animation selector must ONLY animate the first child, not siblings.
        let fc_anim = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect:first-child { animation:fade 1s linear forwards; }</style><g><rect id="first" width="10" height="10" opacity="0"/><rect id="second" x="12" width="10" height="10" opacity="0"/></g></svg>"#;
        let out_fc = sample_svg_at(fc_anim, 1.0, None);
        assert!(
            out_fc.contains(r#"<rect id="first" width="10" height="10" opacity="1"/>"#)
                && out_fc.contains(r#"<rect id="second" x="12" width="10" height="10" opacity="0"/>"#),
            "Self-review: rect:first-child must not animate second rect: {out_fc}"
        );
    }

    #[test]
    fn round35_viewbox_panic_root_set_f64_smil_style_cascade_symbol_and_escapes() {
        // R35-01 (P1): Short/malformed nested `viewBox` (<= 3 numbers) must never panic.
        for bad_vb in ["", "0", "0 0", "0 0 24"] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move {{ from {{ transform:translateX(2px) }} to {{ transform:translateX(100%) }} }} g {{ animation:move 1s linear forwards; transform-box:fill-box }}</style><g><svg width="60" height="40" viewBox="{bad_vb}"><rect width="24" height="10"/></svg></g></svg>"#
            );
            let out = sample_svg_at(&svg, 0.5, None);
            assert!(
                out.contains("translate(13 0)"),
                "R35-01 (viewBox='{bad_vb}'): must not panic and keep rect width 24: {out}"
            );
        }

        // R35-02: Root `<svg>` without `viewBox` targeted by `<set href="#root" attributeName="viewBox"/>`
        // must produce valid XML with a single `viewBox="0 0 12 12"`.
        let r35_02 = r##"<svg xmlns="http://www.w3.org/2000/svg" id="root" width="24" height="24"><rect width="24" height="24"/><g><set href="#root" attributeName="viewBox" to="0 0 12 12" begin="0s" dur="1s"/></g></svg>"##;
        let out_02 = sample_svg_at(r35_02, 0.5, None);
        assert!(
            Document::parse(&out_02).is_ok()
                && out_02.matches("viewBox=").count() == 1
                && out_02.contains(r#"viewBox="0 0 12 12""#),
            "R35-02: root animated viewBox must not emit duplicate viewBox attribute: {out_02}"
        );

        // R35-03: `restart="whenNotActive"` with non-binary-exact `dur="0.7s"` and `begin="0s;0.7s"`
        // must allow exact-boundary restart at 0.7s (opacity=0.5 at 1.05s).
        let r35_03 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" values="0;1" begin="0s;0.7s" dur="0.7s" restart="whenNotActive"/></rect></svg>"#;
        let out_03 = sample_svg_at(r35_03, 1.05, None);
        assert!(
            out_03.contains(r#"opacity="0.5""#),
            "R35-03: 0.7s exact-boundary restart must succeed: {out_03}"
        );

        // R35-04: Syncbase `a.end` on a sub-ULP positive-dur `<set id="a" begin="1s" dur="1e-8s"/>`
        // must NOT fire at `1.0_f32` while `a` is still active, and MUST fire at `1.0_f32.next_up()`.
        let r35_04 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0" opacity="1"><set id="a" attributeName="opacity" to="0" begin="1s" dur="0.00000001s"/><set attributeName="x" to="12" begin="a.end" dur="1s"/></rect></svg>"#;
        let at_start = sample_svg_at(r35_04, 1.0_f32, None);
        assert!(
            at_start.contains(r#"opacity="0""#) && at_start.contains(r#"x="0""#),
            "R35-04 at 1.0: a active and b not started yet: {at_start}"
        );
        let after_end = sample_svg_at(r35_04, 1.0_f32.next_up(), None);
        assert!(
            after_end.contains(r#"opacity="1""#) && after_end.contains(r#"x="12""#),
            "R35-04 at 1.0.next_up(): a ended and b active: {after_end}"
        );

        // R35-05: Selector list specificity upgrade (`rect, #a[style] { display:none }` over `.show { display:inline }`)
        // must be detected and compensated when `#a` receives inline style.
        let r35_05 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes move { from { transform:translateX(0px) } to { transform:translateX(8px) } } rect { transform:translateX(0px) } #a { animation:move 1s linear forwards } rect, #a[style] { display:none } .show { display:inline }</style><rect id="a" class="show" width="12" height="12"/><rect x="32" width="12" height="12"/></svg>"##;
        let out_05 = sample_svg_at(r35_05, 0.5, None);
        assert!(
            out_05.contains("display:inline"),
            "R35-05: #a must retain display:inline over upgraded #a[style]: {out_05}"
        );

        // R35-06: Descendant `g[style] rect { display:none }` activated when ancestor `<g>` gets inline style
        // must compensate `display:inline` on descendant `<rect>`, without touching static group's `<rect>`.
        let r35_06 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes move { from { transform:translateX(0px) } to { transform:translateX(8px) } } g { transform:translateX(0px) } #a { animation:move 1s linear forwards } g[style] rect { display:none }</style><g id="a"><rect width="12" height="12" fill="blue"/></g><g><rect x="32" width="12" height="12" fill="red"/></g></svg>"##;
        let out_06 = sample_svg_at(r35_06, 0.5, None);
        assert!(
            out_06.contains(r#"<rect width="12" height="12" fill="blue" style="display:inline"/>"#)
                && out_06.contains(r#"<rect x="32" width="12" height="12" fill="red"/>"#),
            "R35-06: descendant rect under animated g must compensate display:inline: {out_06}"
        );

        // R35-07: Shared `transform-box:fill-box` rule must be neutralized by inline `transform-box:view-box`
        // so the baked `matrix(2,0,0,2,-10,-4)` does not double-apply the `(10, 4)` fill-box origin.
        let r35_07 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes grow { from { transform:scale(1) } to { transform:scale(2) } } rect { transform:scale(1); transform-box:fill-box; transform-origin:0 0; } #a { animation:grow 1s linear forwards }</style><rect id="a" x="10" y="4" width="4" height="4"/><rect x="32" y="4" width="4" height="4"/></svg>"##;
        let out_07 = sample_svg_at(r35_07, 1.0, None);
        assert!(
            out_07.contains("transform:matrix(2,0,0,2,-10,-4);transform-origin:0 0;transform-box:view-box"),
            "R35-07: shared fill-box rule must emit transform-box:view-box alongside baked matrix: {out_07}"
        );

        // R35-12: Uninstantiated `<symbol>` inside an animated `<g>` must NOT contribute to fill-box.
        let r35_12 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><symbol id="s"><rect width="100%" height="100%"/></symbol><use href="#s" width="60" height="40"/></g></svg>"##;
        let out_12 = sample_svg_at(r35_12, 0.5, None);
        assert!(
            out_12.contains("translate(31 0)"),
            "R35-12: inert <symbol> inside <g> must not inflate fill-box to 240 (expected 31): {out_12}"
        );

        // R35-14: Escaped CSS identifier `#a\.b` must match `<rect id="a.b"/>`, while compound `#a.b` does not.
        let r35_14 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } #a\.b { animation:fade 1s linear forwards }</style><rect id="a.b" width="24" height="24" opacity="0"/></svg>"##;
        assert!(
            inspect_svg_animation(r35_14).is_some(),
            "R35-14: #a\\.b animation must be detected"
        );
        let out_14 = sample_svg_at(r35_14, 1.0, None);
        assert!(
            out_14.contains(r#"opacity="1""#),
            "R35-14: #a\\.b must animate <rect id=\"a.b\"> to opacity=1: {out_14}"
        );
        let r35_14_ctrl = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } #a.b { animation:fade 1s linear forwards }</style><rect id="a.b" width="24" height="24" opacity="0"/></svg>"##;
        assert!(
            inspect_svg_animation(r35_14_ctrl).is_none(),
            "R35-14 control: unescaped compound #a.b must NOT match id=\"a.b\""
        );
    }

    #[test]
    fn long_30s_loop_preserves_full_cycle_duration_without_seam_jump() {
        let loc = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><path d="M12 2v20"/><animateTransform attributeName="transform" type="rotate" begin="0.7s" dur="30s" repeatCount="indefinite" values="0 12 12;360 12 12"/></g></svg>"#;
        let spec = inspect_svg_animation(loc).expect("30s loop spec");
        assert!(
            (spec.duration_ms() - 30_000.0).abs() < 1.0,
            "30s loop must not be truncated to 12s, got {}ms",
            spec.duration_ms()
        );
        assert!(spec.frame_count <= 60, "frame count must stay bounded: {}", spec.frame_count);
    }

    #[test]
    fn combine_loop_periods_avoids_aliasing_and_partial_lcm_while_preserving_harmonic_loops() {
        // Single or exact-harmonic slow tracks keep their full period up to 60s.
        assert!((combine_loop_periods(&[30.0]) - 30.0).abs() < 1e-3);
        assert!((combine_loop_periods(&[6.0, 30.0]) - 30.0).abs() < 1e-3);
        assert!((combine_loop_periods(&[15.0]) - 15.0).abs() < 1e-3);

        // Low-ratio multi-track loops within 12s take exact LCM.
        assert!((combine_loop_periods(&[1.5, 2.0]) - 6.0).abs() < 1e-3);
        assert!((combine_loop_periods(&[0.75, 2.0]) - 6.0).abs() < 1e-3);
        assert!((combine_loop_periods(&[1.0, 2.0, 3.0]) - 6.0).abs() < 1e-3);
        assert!((combine_loop_periods(&[0.75, 9.0]) - 9.0).abs() < 1e-3);

        // High-aliasing / coprime multi-track icons fall back to max_dur (no 40s aliasing, no partial LCM).
        assert!((combine_loop_periods(&[2.5, 8.0]) - 8.0).abs() < 1e-3); // svg-loaders/circles
        assert!(
            (combine_loop_periods(&[1.05, 1.11, 1.17, 1.23, 1.29, 1.35]) - 1.35).abs() < 1e-3
        ); // lucide-animated/spray-can
        assert!((combine_loop_periods(&[1.4, 2.0, 4.3]) - 4.3).abs() < 1e-3); // svg-loaders/audio
        assert!((combine_loop_periods(&[0.3, 0.8, 1.0]) - 1.0).abs() < 1e-3); // washing-machine
    }

    #[test]
    fn round36_review_regressions() {
        // R36-01: Non-zero begin `0.1s;0.3s` with `dur="0.2s"` and `restart="whenNotActive"` must
        // accept the second interval at 0.3s despite binary `0.1 + 0.2 = 0.30000000000000004`,
        // while still rejecting a genuinely earlier restart (`0.2999999s`).
        let r36_01 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" values="0;1" begin="0.1s;0.3s" dur="0.2s" restart="whenNotActive"/></rect></svg>"#;
        let out_01 = sample_svg_at(r36_01, 0.4, None);
        assert!(
            out_01.contains(r#"opacity="0.5""#),
            "R36-01: begin=0.1s;0.3s dur=0.2s must restart at 0.3s (opacity=0.5 at 0.4s): {out_01}"
        );
        let r36_01_early = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" opacity="0"><animate attributeName="opacity" values="0;1" begin="0.1s;0.2999999s" dur="0.2s" restart="whenNotActive"/></rect></svg>"#;
        let out_01_early = sample_svg_at(r36_01_early, 0.4, None);
        assert!(
            out_01_early.contains(r#"opacity="0""#),
            "R36-01 control: genuinely early 0.2999999s restart must still be rejected: {out_01_early}"
        );

        // R36-02: Syncbase `id.end` with negative offset (`a.end-32s`) must keep full `f64` precision
        // while direct `a.end` still never fires at `a.begin`.
        let r36_02 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><set id="a" attributeName="opacity" to="0" begin="32s" dur="0.000001s"/><set attributeName="x" to="12" begin="a.end-32s" dur="1s"/></rect></svg>"#;
        let out_02 = sample_svg_at(r36_02, 0.000002, None);
        assert!(
            out_02.contains(r#"x="12""#),
            "R36-02: a.end-32s must be active at 2µs: {out_02}"
        );
        let out_02_zero = sample_svg_at(r36_02, 0.0, None);
        assert!(
            out_02_zero.contains(r#"x="0""#),
            "R36-02 control: a.end-32s must NOT fire at t=0: {out_02_zero}"
        );
        // Multi-hop syncbase: a -> c (a.end) -> d (c.begin-32s)
        let r36_02_hop = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0" y="0"><set id="a" attributeName="opacity" to="0" begin="32s" dur="0.000001s"/><set id="c" attributeName="y" to="5" begin="a.end" dur="1s"/><set attributeName="x" to="12" begin="c.begin-32s" dur="1s"/></rect></svg>"#;
        let out_02_hop_early = sample_svg_at(r36_02_hop, 0.000002, None);
        assert!(
            out_02_hop_early.contains(r#"x="12""#),
            "R36-02 multi-hop: c.begin-32s must preserve f64 precision: {out_02_hop_early}"
        );
        let out_02_hop_32 = sample_svg_at(r36_02_hop, 32.0, None);
        assert!(
            out_02_hop_32.contains(r#"y="0""#),
            "R36-02 multi-hop: c (a.end) must NOT fire at t=32.0: {out_02_hop_32}"
        );
        let out_02_hop_next = sample_svg_at(r36_02_hop, 32.0_f32.next_up(), None);
        assert!(
            out_02_hop_next.contains(r#"y="5""#),
            "R36-02 multi-hop: c (a.end) must fire at 32.0.next_up(): {out_02_hop_next}"
        );

        // R36-03: Same-attribute SMIL priority must compare `started_at` in `f64` precision.
        let r36_03 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><set attributeName="x" to="12" begin="1.00000001s" dur="1s"/><set attributeName="x" to="3" begin="1s" dur="1s"/></rect></svg>"#;
        let out_03 = sample_svg_at(r36_03, 1.5, None);
        assert!(
            out_03.contains(r#"x="12""#),
            "R36-03: later-started 1.00000001s track must beat earlier 1s track: {out_03}"
        );

        // R36-04: `sample_svg_frames_with_bleed` must NOT overwrite an animated root `viewBox`.
        let r36_04 = r##"<svg xmlns="http://www.w3.org/2000/svg" id="root" width="24" height="24"><rect x="-1" width="8" height="8"/><g><set href="#root" attributeName="viewBox" to="0 0 12 12" begin="0s" dur="1s"/></g></svg>"##;
        let (frames_04, bleed_04) = sample_svg_frames_with_bleed(r36_04, 3, None);
        assert_eq!(bleed_04, 0.0, "R36-04: animated root viewBox must disable uniform bleed");
        assert!(
            frames_04[0].contains(r#"viewBox="0 0 12 12""#),
            "R36-04: active frame must preserve animated viewBox=0 0 12 12: {}",
            frames_04[0]
        );
        assert!(
            frames_04[2].contains(r#"viewBox="0 0 24 24""#),
            "R36-04: post-end frame must restore static viewBox=0 0 24 24: {}",
            frames_04[2]
        );

        // R36-05: Namespaced `meta:viewBox` / `meta:opacity` must NOT suppress unnamespaced animated attrs.
        let r36_05 = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:meta="urn:example:metadata" id="root" width="24" height="24" meta:viewBox="metadata"><rect width="12" height="12" meta:opacity="keep"/><set href="#root" attributeName="viewBox" to="0 0 12 12" dur="1s"/><set href="#r" attributeName="opacity" to="0.4" dur="1s"/></svg>"##;
        let out_05 = sample_svg_at(r36_05, 0.5, None);
        assert!(
            out_05.contains(r#"meta:viewBox="metadata""#) && out_05.contains(r#"viewBox="0 0 12 12""#),
            "R36-05: meta:viewBox must not suppress animated viewBox: {out_05}"
        );

        // R36-06: Zero-size `viewBox` disables nested `<svg>` rendering; 5-value malformed `viewBox` is ignored.
        let r36_06_zero = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><rect width="10" height="10"/><svg width="60" height="40" viewBox="0 0 0 24"><rect width="60" height="20"/></svg></g></svg>"#;
        let out_06_zero = sample_svg_at(r36_06_zero, 0.5, None);
        assert!(
            out_06_zero.contains("translate(6 0)"),
            "R36-06: zero-width viewBox nested <svg> must not contribute to fill-box (expected 6): {out_06_zero}"
        );
        let r36_06_five = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:fill-box }</style><g><svg width="60" height="60" viewBox="0 0 10 10 99"><rect width="10" height="10"/></svg></g></svg>"#;
        let out_06_five = sample_svg_at(r36_06_five, 0.5, None);
        assert!(
            out_06_five.contains("translate(6 0)"),
            "R36-06: malformed 5-value viewBox must be ignored instead of scaling 6x (expected 6): {out_06_five}"
        );

        // R36-07: Collinear interior vertex with `stroke-linejoin="round"` must not bloat bbox to full disc.
        let r36_07 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box }</style><g><polyline points="10,20 11,20 110,20" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt" stroke-linejoin="round"/></g></svg>"#;
        let out_07 = sample_svg_at(r36_07, 0.5, None);
        assert!(
            out_07.contains("translate(51 0)"),
            "R36-07: collinear round-join polyline must have width 100 (midpoint 51): {out_07}"
        );

        // R36-08: Stylesheet `stroke-miterlimit:1` (and inherited `<g>` miterlimit) must fall back to bevel join.
        let r36_08 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box } polyline { stroke-miterlimit:1 }</style><g><polyline points="10,10 20,20 10,30" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt" stroke-linejoin="miter"/></g></svg>"#;
        let out_08 = sample_svg_at(r36_08, 0.5, None);
        assert!(
            out_08.contains("translate(13.071 0)"),
            "R36-08: CSS stroke-miterlimit:1 must clamp 90-deg miter to bevel (expected 13.071): {out_08}"
        );

        // R36-09: Standalone shared `transform-origin` / `transform-box !important` rules must be neutralized.
        let r36_09 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"><style>@keyframes grow { from { transform:scale(1) } to { transform:scale(2) } } rect { transform-origin:10px 4px; transform-box:fill-box !important } #a { animation:grow 1s linear forwards } #b { transform:scale(1) }</style><rect id="a" x="10" y="4" width="4" height="4"/><rect id="b" x="32" y="4" width="4" height="4"/></svg>"##;
        let out_09 = sample_svg_at(r36_09, 1.0, None);
        assert!(
            out_09.contains("transform-origin:0 0;transform-box:view-box !important"),
            "R36-09: standalone shared transform-origin/transform-box !important must be neutralized on #a: {out_09}"
        );

        // R36-10: Stripping inline `animation:` that caused `rect[style] { display:inline }` to lose match
        // must compensate `display:inline` so `rect { display:none }` does not hide the element.
        let r36_10 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { display:none } rect[style] { display:inline }</style><rect width="24" height="24" style="animation:fade 1s linear forwards"/></svg>"#;
        let out_10 = sample_svg_at(r36_10, 0.5, None);
        assert!(
            out_10.contains(r#"style="display:inline""#) && out_10.contains(r#"opacity="0.5""#),
            "R36-10: lost [style] match must compensate display:inline: {out_10}"
        );

        // R36-11: Hex escape with terminating space (`#a\2e b`) must match `<rect id="a.b"/>`.
        let r36_11 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } #a\2e b { animation:fade 1s linear forwards }</style><rect id="a.b" width="24" height="24" opacity="0"/></svg>"##;
        assert!(
            inspect_svg_animation(r36_11).is_some(),
            "R36-11: #a\\2e b animation must be detected"
        );
        let out_11 = sample_svg_at(r36_11, 1.0, None);
        assert!(
            out_11.contains(r#"opacity="1""#),
            "R36-11: #a\\2e b must animate <rect id=\"a.b\"> to opacity=1: {out_11}"
        );
    }

    #[test]
    fn round37_review_regressions() {
        // R37-01: Indefinite-repeat interval (`end = +∞`) must reject `restart="whenNotActive"`
        // at finite `0.5s`, and truncate under `restart="always"`.
        let r37_01_wna = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><animate attributeName="x" values="0;20" begin="0s;0.5s" dur="2s" repeatCount="indefinite" restart="whenNotActive"/></rect></svg>"#;
        let out_01_wna = sample_svg_at(r37_01_wna, 1.0, None);
        assert!(
            out_01_wna.contains(r#"x="10""#),
            "R37-01: indefinite whenNotActive must ignore 0.5s begin (x=10 at t=1.0): {out_01_wna}"
        );
        let r37_01_always = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><animate id="a" attributeName="x" values="0;20" begin="0s;0.5s" dur="2s" repeatCount="indefinite" restart="always"/><set attributeName="y" to="9" begin="a.end" dur="1s"/></rect></svg>"#;
        let out_01_always = sample_svg_at(r37_01_always, 1.0, None);
        assert!(
            out_01_always.contains(r#"x="5""#) && out_01_always.contains(r#"y="9""#),
            "R37-01 control: indefinite always must truncate first interval at 0.5s (x=5, y=9): {out_01_always}"
        );

        // R37-02: Positive duration underflowing `f64` addition (`1s + 1e-20s == 1.0_f64`) must
        // NOT fire `a.end` at `1.0`, and MUST fire at `1.0_f32.next_up()` and `1.5`.
        let r37_02 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0" opacity="1"><set id="a" attributeName="opacity" to="0" begin="1s" dur="0.00000000000000000001s"/><set attributeName="x" to="12" begin="a.end" dur="1s"/></rect></svg>"#;
        let out_02_at1 = sample_svg_at(r37_02, 1.0, None);
        assert!(
            out_02_at1.contains(r#"x="0""#),
            "R37-02: a.end must NOT fire at t=1.0 while a is active: {out_02_at1}"
        );
        let out_02_next = sample_svg_at(r37_02, 1.0_f32.next_up(), None);
        let out_02_mid = sample_svg_at(r37_02, 1.5, None);
        assert!(
            out_02_next.contains(r#"x="12""#) && out_02_mid.contains(r#"x="12""#),
            "R37-02: a.end must fire at 1.0.next_up() and 1.5: next={out_02_next} mid={out_02_mid}"
        );

        // R37-03: Arithmetically equivalent start times (`0.1s + 0.2s` vs `0.3s`) must tie-break
        // by document order, while genuinely later `1.00000001s` still beats `1s`.
        let r37_03 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><set id="a" attributeName="y" to="1" begin="0.1s" dur="0.2s"/><set attributeName="x" to="12" begin="a.end" dur="1s"/><set attributeName="x" to="3" begin="0.3s" dur="1s"/></rect></svg>"#;
        let out_03 = sample_svg_at(r37_03, 0.5, None);
        assert!(
            out_03.contains(r#"x="3""#),
            "R37-03: later doc-order track at 0.3s must beat arithmetically equal a.end (0.1+0.2): {out_03}"
        );

        // R37-04: Namespace-prefixed root `<s:svg>` must actually expand its `viewBox` when bleed > 0.
        let r37_04 = r#"<s:svg xmlns:s="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><s:rect x="-1" width="8" height="8"><s:animate attributeName="opacity" values="1;0.5" dur="1s" fill="freeze"/></s:rect></s:svg>"#;
        let (frames_04, bleed_04) = sample_svg_frames_with_bleed(r37_04, 3, None);
        assert!(
            bleed_04 > 0.0 && !frames_04[0].contains(r#"viewBox="0 0 24 24""#) && frames_04[0].contains("viewBox=\"-"),
            "R37-04: <s:svg> root must expand viewBox to match positive bleed={bleed_04}: {}",
            frames_04[0]
        );

        // R37-05: Tiny animated `viewBox` (`0.0001 -> 0.00005`) must disable uniform bleed, and tiny
        // static `viewBox` with overflow must expand without rounding to `viewBox="0 0 0 0"`.
        let r37_05_anim = r##"<svg xmlns="http://www.w3.org/2000/svg" id="root" width="24" height="24" viewBox="0 0 0.0001 0.0001"><rect x="-0.00001" width="0.00004" height="0.00004"/><set href="#root" attributeName="viewBox" to="0 0 0.00005 0.00005" dur="1s"/></svg>"##;
        let (frames_05_anim, bleed_05_anim) = sample_svg_frames_with_bleed(r37_05_anim, 3, None);
        assert_eq!(bleed_05_anim, 0.0, "R37-05: tiny animated viewBox must disable bleed");
        assert!(
            frames_05_anim[0].contains(r#"viewBox="0 0 0.00005 0.00005""#),
            "R37-05: tiny animated viewBox must remain intact: {}",
            frames_05_anim[0]
        );
        let r37_05_static = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 0.0001 0.0001"><rect x="-0.00001" width="0.00004" height="0.00004"><animate attributeName="opacity" values="1;0.5" dur="1s" fill="freeze"/></rect></svg>"#;
        let (frames_05_static, bleed_05_static) = sample_svg_frames_with_bleed(r37_05_static, 3, None);
        assert!(
            bleed_05_static > 0.0
                && !frames_05_static[0].contains(r#"viewBox="0 0 0 0""#)
                && Document::parse(&frames_05_static[0])
                    .ok()
                    .and_then(|d| reliable_view_box(d.root_element()))
                    .is_some_and(|vb| vb[2] > 0.0001 && vb[3] > 0.0001),
            "R37-05: tiny static viewBox expansion must preserve positive dimensions: {}",
            frames_05_static[0]
        );

        // R37-06: `stroke-miterlimit:unset` inherits parent's `1` (midpoint 13.071), while
        // `stroke-miterlimit:initial` resets to `4` (midpoint 16.607).
        let r37_06_unset = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; stroke-miterlimit:1 } polyline { stroke-miterlimit:unset }</style><g><polyline points="10,10 20,20 10,30" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt" stroke-linejoin="miter"/></g></svg>"#;
        let out_06_unset = sample_svg_at(r37_06_unset, 0.5, None);
        assert!(
            out_06_unset.contains("translate(13.071 0)"),
            "R37-06: stroke-miterlimit:unset must inherit parent limit 1 (expected 13.071): {out_06_unset}"
        );
        let r37_06_initial = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; stroke-miterlimit:1 } polyline { stroke-miterlimit:initial }</style><g><polyline points="10,10 20,20 10,30" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt" stroke-linejoin="miter"/></g></svg>"#;
        let out_06_initial = sample_svg_at(r37_06_initial, 0.5, None);
        assert!(
            out_06_initial.contains("translate(16.607 0)"),
            "R37-06 control: stroke-miterlimit:initial must reset to 4 (expected 16.607): {out_06_initial}"
        );

        // R37-07: Losing `[style*="animation"] { fill:green }` must NOT promote losing inline
        // `fill:none` to `fill:none !important` over `rect { fill:red !important }`.
        let r37_07 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity:0 } to { opacity:1 } } rect { fill:red !important } rect[style*="animation"] { fill:green }</style><rect width="24" height="24" style="fill:none;animation:fade 1s linear forwards"/></svg>"#;
        let out_07 = sample_svg_at(r37_07, 0.5, None);
        assert!(
            !out_07.contains("fill:none !important"),
            "R37-07: losing inline fill:none must not be promoted to !important over fill:red !important: {out_07}"
        );

        // R37-09: Higher-priority replace `<animateTransform>` must clear earlier additive transform,
        // while lower-priority replace followed by higher-priority additive keeps both.
        let r37_09_add_then_rep = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><animateTransform href="#r" attributeName="transform" type="scale" additive="sum" values="-1 1;-1 2" dur="1s"/><rect id="r" x="4" y="4" width="4" height="4"><animateTransform attributeName="transform" type="scale" values="1 1;1 2" dur="1s"/></rect></svg>"##;
        let out_09_a = sample_svg_at(r37_09_add_then_rep, 0.0, None);
        assert!(
            out_09_a.contains(r#"transform="scale(1 1)""#) && !out_09_a.contains("scale(-1 1)"),
            "R37-09: later replace must clear earlier additive transform: {out_09_a}"
        );
        let r37_09_rep_then_add = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><animateTransform href="#r" attributeName="transform" type="scale" values="1 1;1 2" dur="1s"/><rect id="r" x="4" y="4" width="4" height="4"><animateTransform attributeName="transform" type="scale" additive="sum" values="-1 1;-1 2" dur="1s"/></rect></svg>"##;
        let out_09_b = sample_svg_at(r37_09_rep_then_add, 0.0, None);
        assert!(
            out_09_b.contains(r#"transform="scale(1 1) scale(-1 1)""#),
            "R37-09 control: earlier replace + later additive must compose both: {out_09_b}"
        );
    }

    #[test]
    fn round38_review_regressions() {
        // R38-01: Positive duration underflowing `f64` addition at a rounding-up `f32` begin
        // (`1.1_f32 > 1.1_f64`) must NOT trigger `a.end` at `1.1_f32`, and MUST trigger at `next_up()`.
        let r38_01 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect id="r" width="8" height="8" x="0" y="0"><set id="a" attributeName="y" to="4" begin="1.1s" dur="0.00000000000000000001s"/></rect><set href="#r" attributeName="x" to="12" begin="a.end" dur="1s"/></svg>"##;
        let out_01_start = sample_svg_at(r38_01, 1.1_f32, None);
        assert!(
            out_01_start.contains(r#"x="0""#) && out_01_start.contains(r#"y="4""#),
            "R38-01: a.end must NOT fire at rounding-up 1.1_f32 while a is active: {out_01_start}"
        );
        let out_01_next = sample_svg_at(r38_01, 1.1_f32.next_up(), None);
        assert!(
            out_01_next.contains(r#"x="12""#) && out_01_next.contains(r#"y="0""#),
            "R38-01: a.end must fire at 1.1_f32.next_up(): {out_01_next}"
        );

        // R38-02: Arithmetically equivalent begins (`0.3s;a.end` where `a` is `0.1s + 0.2s`)
        // must deduplicate into one begin instead of creating a phantom truncated interval.
        let r38_02 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><set id="a" attributeName="y" to="1" begin="0.1s" dur="0.2s"/><set id="b" attributeName="opacity" to="0.5" begin="0.3s;a.end" dur="1s"/><set attributeName="x" to="12" begin="b.end" dur="1s"/></rect></svg>"#;
        let out_02_mid = sample_svg_at(r38_02, 0.5, None);
        let out_02_after = sample_svg_at(r38_02, 1.5, None);
        assert!(
            out_02_mid.contains(r#"x="0""#) && out_02_after.contains(r#"x="12""#),
            "R38-02: b.end must fire at 1.3s, not prematurely at 0.3s: mid={out_02_mid} after={out_02_after}"
        );

        // R38-03: Later replace `<animateTransform>` must NOT discard an earlier `<animateMotion>`.
        let r38_03 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="-8" y="4" width="4" height="4"><animateMotion path="M0 0L20 0" dur="1s"/><animateTransform attributeName="transform" type="scale" values="1;1" dur="1s"/></rect></svg>"#;
        let out_03 = sample_svg_at(r38_03, 0.5, None);
        assert!(
            out_03.contains("translate(10 0)") && out_03.contains("scale(1)"),
            "R38-03: animateMotion must survive later replace animateTransform: {out_03}"
        );

        // R38-04: Distant-origin dynamic `viewBox` pan (`1000000 -> 1000008` on width `10`) must
        // be detected as dynamic (disabling uniform bleed), while static `1000000` still bleeds.
        let r38_04 = r##"<svg xmlns="http://www.w3.org/2000/svg" id="root" width="100" height="100" viewBox="1000000 0 10 10"><rect x="999999" y="1" width="4" height="4"/><set href="#root" attributeName="viewBox" to="1000008 0 10 10" dur="1s"/></svg>"##;
        let (frames_04, bleed_04) = sample_svg_frames_with_bleed(r38_04, 3, None);
        assert_eq!(bleed_04, 0.0, "R38-04: distant-origin dynamic viewBox must disable bleed");
        assert!(
            frames_04[0].contains(r#"viewBox="1000008 0 10 10""#),
            "R38-04: active frame must keep panned viewBox: {}",
            frames_04[0]
        );

        // R38-05: Prefixed `<s:style>` and root wrapper `<s:g>` must remain in SVG namespace
        // when the root declares a non-SVG default namespace (`xmlns="urn:metadata"`).
        let r38_05 = r#"<s:svg xmlns:s="http://www.w3.org/2000/svg" xmlns="urn:metadata" viewBox="0 0 24 24"><s:style>rect { fill:red }</s:style><s:rect width="24" height="24"><s:animate attributeName="opacity" values="0;1" dur="1s"/></s:rect></s:svg>"#;
        let out_05 = sample_svg_at(r38_05, 0.5, None);
        let doc_05 = Document::parse(&out_05).expect("R38-05 output must be valid XML");
        let style_el = doc_05
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "style")
            .expect("R38-05 style element must survive");
        assert_eq!(
            style_el.tag_name().namespace(),
            Some("http://www.w3.org/2000/svg"),
            "R38-05: <s:style> must remain in SVG namespace: {out_05}"
        );

        // R38-06: `stroke-miterlimit:revert` inherits parent's `1` (midpoint 13.071).
        let r38_06 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move { from { transform:translateX(2px) } to { transform:translateX(100%) } } g { animation:move 1s linear forwards; transform-box:stroke-box; stroke-miterlimit:1 } polyline { stroke-miterlimit:revert }</style><g><polyline points="10,10 20,20 10,30" fill="none" stroke="black" stroke-width="20" stroke-linecap="butt" stroke-linejoin="miter"/></g></svg>"#;
        let out_06 = sample_svg_at(r38_06, 0.5, None);
        assert!(
            out_06.contains("translate(13.071 0)"),
            "R38-06: stroke-miterlimit:revert must inherit parent limit 1 (expected 13.071): {out_06}"
        );

        // R38-07: Case-sensitive SVG fragment references (`url(#g)` vs `url(#G)`) must NOT be
        // treated as equal during `[style]` compensation.
        let r38_07 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"><stop offset="0" stop-color="red"/></linearGradient><linearGradient id="G"><stop offset="0" stop-color="blue"/></linearGradient></defs><style>rect { opacity:1; fill:url(#g) } rect[style] { fill:url(#G) }</style><rect id="r" width="24" height="24"/><set href="#r" attributeName="opacity" to="0.5" dur="1s"/></svg>"##;
        let out_07 = sample_svg_at(r38_07, 0.5, None);
        assert!(
            out_07.contains("fill:url(#g)"),
            "R38-07: url(#g) vs url(#G) must compensate fill:url(#g): {out_07}"
        );

        // R38-08: CSS custom properties (`--Ink`) must preserve exact case under `[style]` compensation.
        let r38_08 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>circle[style] { opacity:0.5 }</style><rect width="24" height="24" style="--Ink:red;fill:var(--Ink)"><animate attributeName="opacity" values="0;1" dur="1s"/></rect></svg>"#;
        let out_08 = sample_svg_at(r38_08, 0.5, None);
        assert!(
            out_08.contains("--Ink:red;fill:var(--Ink)"),
            "R38-08: custom property --Ink must keep exact casing: {out_08}"
        );

        // R38-09: `pathLength` dash scaling on tiny viewBoxes (`0.0008`) must preserve `0.0004 0.0004`
        // instead of rounding to `stroke-dasharray="0 0"`.
        let r38_09 = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 0.0008 0.0008"><line x1="0" y1="0.0004" x2="0.0008" y2="0.0004" stroke="black" stroke-width="0.00005" pathLength="1" stroke-dasharray="0.5 0.5"><animate attributeName="opacity" values="1;0.5" dur="1s"/></line></svg>"#;
        let out_09 = sample_svg_at(r38_09, 0.5, None);
        assert!(
            out_09.contains(r#"stroke-dasharray="0.0004 0.0004""#)
                && !out_09.contains(r#"stroke-dasharray="0 0""#),
            "R38-09: tiny pathLength dasharray must stay 0.0004 0.0004: {out_09}"
        );

        // R39-01 (P1): Finite `f64` begin overflowing `f32::MAX` (`4e38s`) must terminate cleanly
        // without hanging in `distinct_finite_end_f32`.
        let r39_01 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8"><set attributeName="x" to="12" begin="400000000000000000000000000000000000000s" dur="1s"/></rect></svg>"#;
        let spec_39_01 = inspect_svg_animation(r39_01).expect("R39-01 must terminate and return spec");
        assert!(spec_39_01.duration_ms().is_finite());

        // R39-02: Exact integer `SmilTime` keeps `0s` and `1e-16s` distinct (no float-tolerance merge).
        let r39_02 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8"><set attributeName="x" to="10" begin="1e-16s" dur="1s"/><set attributeName="x" to="20" begin="0s" dur="1s"/></rect></svg>"#;
        let out_39_02 = sample_svg_at(r39_02, 0.5, None);
        assert!(
            out_39_02.contains(r#"x="10""#),
            "R39-02: later begin 1e-16s must beat earlier begin 0s: {out_39_02}"
        );

        // R39-03: `<animateMotion>` defaults to `additive="replace"` among motion tracks unless `additive="sum"`.
        let r39_03_rep = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="4" height="4"><animateMotion path="M0,0 L10,0" dur="1s" fill="freeze"/><animateMotion path="M0,0 L0,20" dur="1s" fill="freeze"/></rect></svg>"#;
        let out_39_03_rep = sample_svg_at(r39_03_rep, 0.5, None);
        assert!(
            out_39_03_rep.contains("translate(0 10)") && !out_39_03_rep.contains("translate(5 0)"),
            "R39-03: default animateMotion must replace earlier animateMotion: {out_39_03_rep}"
        );
        let r39_03_sum = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="4" height="4"><animateMotion path="M0,0 L10,0" dur="1s" fill="freeze"/><animateMotion path="M0,0 L0,20" dur="1s" additive="sum" fill="freeze"/></rect></svg>"#;
        let out_39_03_sum = sample_svg_at(r39_03_sum, 0.5, None);
        assert!(
            out_39_03_sum.contains("translate(5 0)") && out_39_03_sum.contains("translate(0 10)"),
            "R39-03: additive=\"sum\" animateMotion must compose with earlier animateMotion: {out_39_03_sum}"
        );

        // R39-05: Distant-origin viewBox pan (`1e8 -> 1e8 + 20` on width `10`) must be detected as dynamic.
        let r39_05 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="100000000 0 10 10"><animate attributeName="viewBox" values="100000000 0 10 10;100000020 0 10 10" dur="1s" fill="freeze"/><rect x="100000000" y="0" width="2" height="2"/></svg>"#;
        let (_, bleed_39_05) = sample_svg_frames_with_bleed(r39_05, 3, None);
        assert_eq!(
            bleed_39_05, 0.0,
            "R39-05: dynamic distant-origin viewBox pan must not freeze static bleed"
        );

        // R40-04: Quoted, escaped, and comment-suffixed keyframe names in `animation` / `animation-name`.
        for r40_04 in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "fade" { from { opacity: 0; } to { opacity: 1; } } rect { animation: "fade" 1s linear forwards; }</style><rect width="24" height="24"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "fade" { from { opacity: 0; } to { opacity: 1; } } rect { animation-name: "fade"; animation-duration: 1s; animation-timing-function: linear; animation-fill-mode: forwards; }</style><rect width="24" height="24"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity: 0; } to { opacity: 1; } } rect { animation: f\61 de/*c*/ 1s linear forwards; }</style><rect width="24" height="24"/></svg>"#,
        ] {
            let spec = inspect_svg_animation(r40_04).expect("R40-04 animation must be detected");
            assert_eq!(spec.duration_ms(), 1000.0);
            let out = sample_svg_at(r40_04, 0.5, None);
            assert!(
                out.contains(r#"opacity="0.5""#) || out.contains("opacity:0.5"),
                "R40-04: quoted/escaped keyframe animation must sample at t=0.5: {out}"
            );
        }

        // R40-05: `@media all` rules must be parsed and static declarations inside them preserved after stripping.
        let r40_05 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@media all { @keyframes fade { from { opacity: 0; } to { opacity: 1; } } rect { fill: red; animation: fade 1s linear forwards; } }</style><rect width="24" height="24"/></svg>"#;
        assert!(inspect_svg_animation(r40_05).is_some());
        let out_40_05 = sample_svg_at(r40_05, 0.5, None);
        assert!(
            out_40_05.contains("fill: red") || out_40_05.contains("fill:red"),
            "R40-05: static fill inside @media all must survive strip_animation_css: {out_40_05}"
        );
        assert!(
            out_40_05.contains(r#"opacity="0.5""#) || out_40_05.contains("opacity:0.5"),
            "R40-05: animation inside @media all must sample: {out_40_05}"
        );

        // R40-06: SVG/XML tag and attribute selectors are case-sensitive (`RECT` != `rect`).
        let r40_06 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes fade { from { opacity: 0; } to { opacity: 1; } } RECT { animation: fade 1s linear; }</style><rect width="24" height="24"/></svg>"#;
        assert!(
            inspect_svg_animation(r40_06).is_none(),
            "R40-06: uppercase RECT selector must not match lowercase SVG <rect>"
        );

        // R40-07: `@namespace` prefix URI must match the element's XML namespace URI, not just the prefix string.
        let r40_07 = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:p="urn:actual" viewBox="0 0 24 24"><style>@namespace p "urn:other"; @keyframes fade { from { opacity: 0; } to { opacity: 1; } } rect[p|k="1"] { animation: fade 1s linear; }</style><rect p:k="1" width="24" height="24"/></svg>"#;
        assert!(
            inspect_svg_animation(r40_07).is_none(),
            "R40-07: mismatched @namespace URI must not match p:k"
        );

        // R40-08: Exact cyclic SMIL period (`0.3s`) ties with `begin="0.3s"` so document order wins.
        let r40_08 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8"><animate id="a" attributeName="x" values="10;10" begin="0s;a.end" dur="0.3s"/><set attributeName="x" to="20" begin="0.3s" dur="0.3s"/></rect></svg>"#;
        let out_40_08 = sample_svg_at(r40_08, 0.3, None);
        assert!(
            out_40_08.contains(r#"x="20""#),
            "R40-08: cyclic 0.3s period must tie exactly with begin=0.3s so later <set> wins: {out_40_08}"
        );

        // R40-09: `begin="-1s" dur="2s" end="1e-20s"` sampled at `0.0s` is still active (`0s < 1e-20s`).
        let r40_09 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="0" width="8" height="8"><animate attributeName="x" values="0;100" begin="-1s" dur="2s" end="1e-20s"/></rect></svg>"#;
        let out_40_09 = sample_svg_at(r40_09, 0.0, None);
        assert!(
            out_40_09.contains(r#"x="50""#),
            "R40-09: interval ending at 1e-20s must still be active at t=0.0s: {out_40_09}"
        );

        // R40-10: High-precision `repeatCount` must freeze at exact 1/3 without `u128` truncation.
        let r40_10 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="0" width="8" height="8"><animate attributeName="x" values="0;100" dur="1.5s" repeatCount="0.333333333333333333333" fill="freeze"/></rect></svg>"#;
        let out_40_10 = sample_svg_at(r40_10, 1.0, None);
        assert!(
            out_40_10.contains(r#"x="33.333""#),
            "R40-10: high-precision repeatCount must freeze at 33.333: {out_40_10}"
        );

        // R41-02: Quoted `@keyframes "none"` must NOT be dropped as unquoted `animation: none`.
        for r41_02 in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "none" { from { opacity:0 } to { opacity:1 } } rect { animation:"none" 1s linear forwards }</style><rect width="24" height="24"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes "NONE" { from { opacity:0 } to { opacity:1 } } rect { animation-name:"NONE"; animation-duration:1s; animation-timing-function:linear; animation-fill-mode:forwards }</style><rect width="24" height="24"/></svg>"#,
        ] {
            assert!(inspect_svg_animation(r41_02).is_some(), "R41-02: quoted \"none\" must be detected");
            let out = sample_svg_at(r41_02, 0.5, None);
            assert!(
                out.contains(r#"opacity="0.5""#) || out.contains("opacity:0.5"),
                "R41-02: quoted \"none\" animation must sample at t=0.5: {out}"
            );
        }

        // R41-05: Uppercase `[STYLE]` must NOT block `pathLength` dash rewriting.
        let r41_05 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>[STYLE] { fill:red }</style><path d="M2 12H22" stroke="black" pathLength="1" stroke-dasharray="0.5 0.5"/></svg>"#;
        let out_41_05 = resolve_path_length_dashes(r41_05);
        assert!(
            out_41_05.contains(r#"stroke-dasharray="10 10""#) && !out_41_05.contains("pathLength"),
            "R41-05: uppercase [STYLE] must not block pathLength rewrite: {out_41_05}"
        );

        // R41-06: Namespaced selector `s|path[pathLength="1"]` must preserve `stroke:red` when stripping `pathLength`.
        let r41_06 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@namespace s "http://www.w3.org/2000/svg"; s|path[pathLength="1"] { stroke:red }</style><path d="M2 12H22" pathLength="1" stroke-dasharray="1"/></svg>"#;
        let out_41_06 = resolve_path_length_dashes(r41_06);
        assert!(
            out_41_06.contains(r#"stroke-dasharray="20" style="stroke:red""#),
            "R41-06: namespaced [pathLength=\"1\"] must compensate stroke:red: {out_41_06}"
        );

        // R41-07: Exact 50ms threshold keeps `0.050000001s` cyclic loop active at third cycle (`t=0.125s`).
        let r41_07 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><animate id="a" attributeName="x" values="10;10" begin="0s;a.end" dur="0.050000001s"/></rect></svg>"#;
        assert!(
            inspect_svg_animation(r41_07).is_some_and(|s| s.loops()),
            "R41-07: 0.050000001s cycle must loop"
        );
        let out_41_07 = sample_svg_at(r41_07, 0.125, None);
        assert!(
            out_41_07.contains(r#"x="10""#),
            "R41-07: third cycle at t=0.125s must keep x=10: {out_41_07}"
        );

        // R41-08: Exact SMIL active cycle progress avoids premature wrap to 0 when `dur=1+1e-20s` at `t=0`.
        let r41_08 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><animate attributeName="x" values="0;100" begin="-1s" dur="1.00000000000000000001s"/></rect></svg>"#;
        let out_41_08 = sample_svg_at(r41_08, 0.0, None);
        assert!(
            out_41_08.contains(r#"x="100""#),
            "R41-08: active cycle near end of 1+1e-20s must stay at x=100, not wrap to 0: {out_41_08}"
        );

        // R41-09: >34-digit repeatCount straddling exact 0.5-tick boundary on dur=3s.
        let r41_09 = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="8" height="8" x="0"><animate attributeName="x" values="0;100" dur="3s" repeatCount="1.{}1{}7" fill="freeze"/></rect></svg>"#,
            "0".repeat(21),
            "6".repeat(11)
        );
        let out_41_09 = sample_svg_at(&r41_09, 4.0, None);
        assert!(
            out_41_09.contains(r#"x="0""#),
            "R41-09: repeatCount slightly above 1+1/(6e21) must freeze at next cycle start x=0: {out_41_09}"
        );

        // R42-03: Stripping `pathLength` must NOT delete lowercase `pathlength="custom"`.
        let r42_03 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>path[pathlength]{stroke:red}</style><path d="M0 5H20" pathLength="1" pathlength="custom" stroke-dasharray="0.5"/></svg>"#;
        let out_42_03 = resolve_path_length_dashes(r42_03);
        assert!(
            out_42_03.contains(r#"pathlength="custom""#)
                && out_42_03.contains(r#"stroke-dasharray="10""#),
            "R42-03: lowercase pathlength attr must be preserved while pathLength is stripped: {out_42_03}"
        );

        // R42-04: Explicit custom namespace `[x|style]` must NOT block `pathLength` dash rewriting.
        let r42_04 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@namespace x "urn:custom"; [x|style]{fill:red}</style><path d="M0 5H20" stroke="black" pathLength="1" stroke-dasharray="0.5"/></svg>"#;
        let out_42_04 = resolve_path_length_dashes(r42_04);
        assert!(
            out_42_04.contains(r#"stroke-dasharray="10""#),
            "R42-04: [x|style] in custom namespace must not block pathLength rewrite: {out_42_04}"
        );

        // R42-05 & R43-02..05: Negated or sibling `[pathLength]` rules must fail closed cleanly,
        // preserving `pathLength` untouched so `:not([pathLength])` never hides paths or siblings,
        // breaks inherited stroke, or overrides inline opacity/dashes.
        for unsafe_pl in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>[STYLE]{fill:red} path:not([pathLength="1"]){display:none}</style><path d="M0 5H20" stroke="black" pathLength="1" stroke-dasharray="0.5"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>path:not([pathLength]){stroke:blue}</style><g stroke="red"><path d="M0 5H20" pathLength="1" stroke-dasharray="0.5"/></g></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>path:not([pathLength]){opacity:0!important}</style><path d="M0 5H20" stroke="black" style="opacity:0.5" pathLength="1" stroke-dasharray="0.5"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>path:not([pathLength]) + rect{display:none}</style><path d="M0 5H20" stroke="black" pathLength="1" stroke-dasharray="0.5"/><rect width="4" height="4"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>path:not([pathLength]){stroke-dasharray:none}</style><path d="M0 5H20" stroke="black" pathLength="1" stroke-dasharray="0.5"/></svg>"#,
        ] {
            let out = resolve_path_length_dashes(unsafe_pl);
            assert_eq!(
                out, unsafe_pl,
                "R43-02..05: unsafe negated/sibling [pathLength] selector must fail closed"
            );
        }

        // R42-06: Exact integer query time (`19.0`) on `1e-14s` repeating period must sample `x="0"`.
        let r42_06 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="10" height="10"><animate attributeName="x" values="0;100" dur="0.00000000000001s" repeatCount="indefinite"/></rect></svg>"#;
        let out_42_06 = sample_svg_at(r42_06, 19.0, None);
        assert!(
            out_42_06.contains(r#"x="0""#),
            "R42-06: exact 19.0s query on 1e-14s period must yield x=0: {out_42_06}"
        );
    }
}
