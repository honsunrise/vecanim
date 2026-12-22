//! Ahead-of-time evaluator for Lottie / After Effects JavaScript expressions (`"x"` fields).
//!
//! Pre-evaluates expression-driven properties across the composition timeline into standard
//! keyframed Lottie JSON properties before lowering to `VA01` IR, keeping the `no_std` runtime
//! free of any scripting engine.

use std::borrow::Cow;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rquickjs::{Context, Ctx, Function, Runtime, Value as JsValue, context::EvalOptions};
use serde_json::{Map, Value, json};

use crate::svg_lower::CompileError;

const MAX_EXPR_SAMPLES: usize = 240;
const EXPR_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
const EXPR_STACK_LIMIT: usize = 512 * 1024;
const EXPR_INTERRUPT_TICK_LIMIT: usize = 500;

/// After Effects expression runtime shim injected once per QuickJS `Context`.
const AE_SHIM_JS: &str = r#"
var __va_seed = 1;
var __va_seed_base = 1;
var __va_timeless = false;
function __va_mixSeed(base, timeless) {
  var s = ((Number(base) | 0) ^ 0x9e3779b9) >>> 0;
  if (!timeless) {
    var tBits = Math.round(Number(time) * 1000000) | 0;
    s = (s ^ Math.imul(tBits, 0x9e3779b1)) >>> 0;
  }
  return s;
}
function seedRandom(seed, timeless) {
  __va_seed_base = Number(seed) | 0;
  __va_timeless = !!timeless;
  __va_seed = __va_mixSeed(__va_seed_base, __va_timeless);
}
function __va_resetFrameRand(layerInd) {
  __va_seed_base = layerInd | 0;
  __va_timeless = false;
  __va_seed = __va_mixSeed(__va_seed_base, false);
}
function __va_rand_next() {
  __va_seed = (__va_seed + 0x6D2B79F5) >>> 0;
  var t = Math.imul(__va_seed ^ (__va_seed >>> 15), 1 | __va_seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
function __va_hash(n) {
  var x = Math.imul((n | 0) ^ 0x27d4eb2d, 0x165667b1);
  x = Math.imul(x ^ (x >>> 15), 0x85ebca6b);
  x = x ^ (x >>> 13);
  return ((x >>> 0) / 4294967296) * 2 - 1;
}
function __va_noise1(t, channel) {
  var i = Math.floor(t);
  var f = t - i;
  var u = f * f * (3 - 2 * f);
  var a = __va_hash(i * 374761393 + channel * 668265263 + (__va_seed_base | 0));
  var b = __va_hash((i + 1) * 374761393 + channel * 668265263 + (__va_seed_base | 0));
  return a + (b - a) * u;
}
function __va_val(v) { return (v && typeof v === 'object' && v.__va_prop) ? v.value : v; }
function __va_isArr(v) { return Array.isArray(v); }
function __va_clone(v) {
  v = __va_val(v);
  if (__va_isArr(v)) return v.slice();
  if (v && typeof v === 'object' && __va_isArr(v.v)) {
    function cp(arr) { return __va_isArr(arr) ? arr.map(function(p) { return __va_isArr(p) ? p.slice() : p; }) : []; }
    return { v: cp(v.v), i: cp(v.i), o: cp(v.o), c: !!v.c };
  }
  return v;
}
function add(a, b) {
  a = __va_val(a); b = __va_val(b);
  if (typeof a === 'string' || typeof b === 'string') return String(a) + String(b);
  if (__va_isArr(a) && __va_isArr(b)) {
    var n = Math.max(a.length, b.length), r = [];
    for (var i = 0; i < n; i++) r.push((a[i] || 0) + (b[i] || 0));
    return r;
  }
  if (__va_isArr(a)) {
    var r = a.slice();
    if (r.length > 0) r[0] = (r[0] || 0) + Number(b);
    return r;
  }
  if (__va_isArr(b)) {
    var r = b.slice();
    if (r.length > 0) r[0] = Number(a) + (r[0] || 0);
    return r;
  }
  return Number(a) + Number(b);
}
function sub(a, b) {
  a = __va_val(a); b = __va_val(b);
  if (__va_isArr(a) && __va_isArr(b)) {
    var n = Math.max(a.length, b.length), r = [];
    for (var i = 0; i < n; i++) r.push((a[i] || 0) - (b[i] || 0));
    return r;
  }
  if (__va_isArr(a)) {
    var r = a.slice();
    if (r.length > 0) r[0] = (r[0] || 0) - Number(b);
    return r;
  }
  if (__va_isArr(b)) {
    var r = b.map(function(x) { return -Number(x); });
    if (r.length > 0) r[0] = Number(a) - (b[0] || 0);
    return r;
  }
  return Number(a) - Number(b);
}
function mul(a, s) {
  a = __va_val(a); s = __va_val(s);
  if (__va_isArr(a)) return a.map(function(x) { return x * Number(s); });
  if (__va_isArr(s)) return s.map(function(x) { return x * Number(a); });
  return Number(a) * Number(s);
}
function div(a, s) {
  a = __va_val(a); s = __va_val(s);
  var d = Number(s);
  if (Math.abs(d) < 1e-12) return __va_isArr(a) ? a.map(function() { return 0; }) : 0;
  if (__va_isArr(a)) return a.map(function(x) { return x / d; });
  return Number(a) / d;
}
function clamp(v, lo, hi) {
  v = __va_val(v); lo = __va_val(lo); hi = __va_val(hi);
  if (__va_isArr(v)) {
    return v.map(function(x, i) {
      var a = Number(__va_isArr(lo) ? lo[i] : lo);
      var b = Number(__va_isArr(hi) ? hi[i] : hi);
      var mn = Math.min(a, b), mx = Math.max(a, b);
      return Math.min(Math.max(Number(x), mn), mx);
    });
  }
  var a = Number(lo), b = Number(hi);
  var mn = Math.min(a, b), mx = Math.max(a, b);
  return Math.min(Math.max(Number(v), mn), mx);
}
function degreesToRadians(d) { return Number(__va_val(d)) * Math.PI / 180; }
function radiansToDegrees(r) { return Number(__va_val(r)) * 180 / Math.PI; }
function length(a, b) {
  a = __va_val(a); b = __va_val(b);
  var v = (b !== undefined) ? sub(a, b) : a;
  if (!__va_isArr(v)) return Math.abs(Number(v));
  var s = 0;
  for (var i = 0; i < v.length; i++) s += v[i] * v[i];
  return Math.sqrt(s);
}
function normalize(v) {
  v = __va_val(v);
  var l = length(v);
  return l > 1e-12 ? div(v, l) : __va_clone(v);
}
function dot(a, b) {
  a = __va_val(a); b = __va_val(b);
  var s = 0, n = Math.min(a.length, b.length);
  for (var i = 0; i < n; i++) s += a[i] * b[i];
  return s;
}
function cross(a, b) {
  a = __va_val(a); b = __va_val(b);
  return [
    (a[1] || 0) * (b[2] || 0) - (a[2] || 0) * (b[1] || 0),
    (a[2] || 0) * (b[0] || 0) - (a[0] || 0) * (b[2] || 0),
    (a[0] || 0) * (b[1] || 0) - (a[1] || 0) * (b[0] || 0)
  ];
}
function __va_lerpVal(a, b, f) {
  a = __va_val(a); b = __va_val(b);
  if (a && b && typeof a === 'object' && typeof b === 'object' && __va_isArr(a.v) && __va_isArr(b.v)) {
    if (a.v.length !== b.v.length) return __va_clone(f < 0.5 ? a : b);
    function lp(pa, pb) {
      var m = Math.min(pa.length, pb.length), out = [];
      for (var k = 0; k < m; k++) {
        out.push([pa[k][0] + (pb[k][0] - pa[k][0]) * f, pa[k][1] + (pb[k][1] - pa[k][1]) * f]);
      }
      return out;
    }
    return { v: lp(a.v, b.v), i: lp(a.i || [], b.i || []), o: lp(a.o || [], b.o || []), c: !!(f < 0.5 ? a.c : b.c) };
  }
  if (__va_isArr(a) && __va_isArr(b)) {
    var n = Math.min(a.length, b.length), r = [];
    for (var i = 0; i < n; i++) r.push(a[i] + (b[i] - a[i]) * f);
    return r;
  }
  return Number(a) + (Number(b) - Number(a)) * f;
}
function __va_interp(t, a, b, c, d, curve) {
  t = __va_val(t); a = __va_val(a); b = __va_val(b); c = __va_val(c); d = __va_val(d);
  var tMin, tMax, v1, v2;
  if (d === undefined) { tMin = 0; tMax = 1; v1 = a; v2 = b; }
  else { tMin = Number(a); tMax = Number(b); v1 = c; v2 = d; }
  var span = tMax - tMin;
  var u = Math.abs(span) > 1e-12 ? (Number(t) - tMin) / span : 0;
  if (u <= 0) return __va_clone(v1);
  if (u >= 1) return __va_clone(v2);
  var f = u;
  if (curve === 1) f = u * u * (3 - 2 * u);
  else if (curve === 2) f = u * u;
  else if (curve === 3) f = 1 - (1 - u) * (1 - u);
  return __va_lerpVal(v1, v2, f);
}
function linear(t, a, b, c, d) { return __va_interp(t, a, b, c, d, 0); }
function ease(t, a, b, c, d) { return __va_interp(t, a, b, c, d, 1); }
function easeIn(t, a, b, c, d) { return __va_interp(t, a, b, c, d, 2); }
function easeOut(t, a, b, c, d) { return __va_interp(t, a, b, c, d, 3); }
function random(a, b) {
  var u = __va_rand_next();
  if (a === undefined) return u;
  if (b === undefined) {
    return __va_isArr(a) ? a.map(function(x) { return __va_rand_next() * x; }) : u * Number(a);
  }
  if (__va_isArr(a) && __va_isArr(b)) {
    return a.map(function(x, i) { return x + (__va_rand_next()) * ((b[i] || 0) - x); });
  }
  return Number(a) + u * (Number(b) - Number(a));
}
function gaussRandom(a, b) {
  var u = (__va_rand_next() + __va_rand_next() + __va_rand_next()) / 3;
  if (a === undefined) return u;
  if (b === undefined) return __va_isArr(a) ? a.map(function(x) { return u * x; }) : u * Number(a);
  return __va_lerpVal(a, b, u);
}
function rgbToHsl(rgba) {
  var r = rgba[0], g = rgba[1], b = rgba[2], a = rgba.length > 3 ? rgba[3] : 1;
  var mx = Math.max(r, g, b), mn = Math.min(r, g, b), l = (mx + mn) / 2, h = 0, s = 0;
  if (mx !== mn) {
    var d = mx - mn;
    s = l > 0.5 ? d / (2 - mx - mn) : d / (mx + mn);
    if (mx === r) h = (g - b) / d + (g < b ? 6 : 0);
    else if (mx === g) h = (b - r) / d + 2;
    else h = (r - g) / d + 4;
    h /= 6;
  }
  return [h, s, l, a];
}
function hslToRgb(hsla) {
  var h = hsla[0], s = hsla[1], l = hsla[2], a = hsla.length > 3 ? hsla[3] : 1;
  if (s === 0) return [l, l, l, a];
  function qf(p, q, t) {
    if (t < 0) t += 1; if (t > 1) t -= 1;
    if (t < 1/6) return p + (q - p) * 6 * t;
    if (t < 1/2) return q;
    if (t < 2/3) return p + (q - p) * (2/3 - t) * 6;
    return p;
  }
  var q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  var p = 2 * l - q;
  return [qf(p, q, h + 1/3), qf(p, q, h), qf(p, q, h - 1/3), a];
}
function framesToTime(f, fps) {
  var rate = fps || (thisComp ? 1 / thisComp.frameDuration : 60);
  return Number(f) / rate;
}
function timeToFrames(t, fps, isDuration) {
  var rate = fps || (thisComp ? 1 / thisComp.frameDuration : 60);
  var v = Number(t !== undefined ? t : time) * rate;
  if (isDuration) {
    if (v > 0) return Math.ceil(v - 1e-6);
    if (v < 0) return Math.floor(v + 1e-6);
    return 0;
  }
  return Math.floor(v + 1e-6);
}
function __va_cubicY(x, x1, y1, x2, y2) {
  if (x <= 0) return 0;
  if (x >= 1) return 1;
  var lo = 0, hi = 1, t = x;
  for (var i = 0; i < 16; i++) {
    t = 0.5 * (lo + hi);
    var u = 1 - t;
    var bx = 3 * u * u * t * x1 + 3 * u * t * t * x2 + t * t * t;
    if (bx < x) lo = t; else hi = t;
  }
  var u2 = 1 - t;
  return 3 * u2 * u2 * t * y1 + 3 * u2 * t * t * y2 + t * t * t;
}
function __va_spatialCubic(p0, to, p3, ti, tArc) {
  var p1 = [p0[0] + to[0], p0[1] + to[1]];
  var p2 = [p3[0] + ti[0], p3[1] + ti[1]];
  function evalB(s) {
    var u = 1 - s;
    var b0 = u * u * u, b1 = 3 * u * u * s, b2 = 3 * u * s * s, b3 = s * s * s;
    return [
      b0 * p0[0] + b1 * p1[0] + b2 * p2[0] + b3 * p3[0],
      b0 * p0[1] + b1 * p1[1] + b2 * p2[1] + b3 * p3[1]
    ];
  }
  var N = 32, cum = [0], prev = evalB(0);
  for (var k = 1; k <= N; k++) {
    var cur = evalB(k / N);
    cum.push(cum[k - 1] + Math.hypot(cur[0] - prev[0], cur[1] - prev[1]));
    prev = cur;
  }
  var total = cum[N];
  if (total <= 1e-6) return __va_clone(p0);
  var target = Math.max(0, Math.min(1, tArc)) * total;
  var lo = 0, hi = N;
  while (lo + 1 < hi) {
    var mid = (lo + hi) >> 1;
    if (cum[mid] < target) lo = mid; else hi = mid;
  }
  var segLen = cum[hi] - cum[lo];
  var frac = segLen > 1e-9 ? (target - cum[lo]) / segLen : 0;
  var s = (lo + frac) / N;
  var pt = evalB(s);
  if (p0.length > 2) pt.push(p0[2] + ((p3[2] || 0) - p0[2]) * tArc);
  return pt;
}
function __va_makeKey(v, t, idx) {
  var k = { value: v, time: t, index: idx, valueOf: function() { return v; } };
  Object.defineProperty(k, 'length', {
    get: function() { return __va_isArr(v) ? v.length : 1; },
    enumerable: false
  });
  [0, 1, 2, 3].forEach(function(i) {
    Object.defineProperty(k, i, {
      get: function() { return __va_isArr(v) ? v[i] : (i === 0 ? v : undefined); },
      enumerable: false
    });
  });
  return k;
}
function __va_makeProp(def) {
  if (def && def.split) {
    var px = __va_makeProp(def.x);
    var py = __va_makeProp(def.y);
    function evalSplit(t) { return [px.valueAtTime(t), py.valueAtTime(t)]; }
    function evalSplitRaw(t) { return [px.__va_rawAt(t), py.__va_rawAt(t)]; }
    function velSplit(t) { return [px.velocityAtTime(t), py.velocityAtTime(t)]; }
    var times = [];
    for (var xi = 1; xi <= px.numKeys; xi++) times.push(px.key(xi).time);
    for (var yi = 1; yi <= py.numKeys; yi++) times.push(py.key(yi).time);
    times.sort(function(a, b) { return a - b; });
    var uniq = [];
    for (var ti = 0; ti < times.length; ti++) {
      if (uniq.length === 0 || Math.abs(times[ti] - uniq[uniq.length - 1]) > 1e-6) {
        uniq.push(times[ti]);
      }
    }
    var sp = {
      __va_prop: true,
      __va_xProp: px,
      __va_yProp: py,
      numKeys: uniq.length,
      valueOf: function() { return evalSplit(time); },
      valueAtTime: evalSplit,
      __va_rawAt: evalSplitRaw,
      velocityAtTime: velSplit,
      speedAtTime: function(t) { return length(velSplit(t)); },
      key: function(idx) {
        var n = uniq.length;
        if (n === 0) return __va_makeKey(evalSplitRaw(0), 0, 1);
        var i = Math.max(0, Math.min(n - 1, (idx | 0) - 1));
        var kt = uniq[i];
        return __va_makeKey(evalSplitRaw(kt), kt, i + 1);
      },
      nearestKey: function(t) {
        var n = uniq.length;
        if (n === 0) return __va_makeKey(evalSplitRaw(0), 0, 1);
        var best = 0, bestD = Math.abs(uniq[0] - t);
        for (var j = 1; j < n; j++) {
          var d = Math.abs(uniq[j] - t);
          if (d < bestD) { bestD = d; best = j; }
        }
        var kt = uniq[best];
        return __va_makeKey(evalSplitRaw(kt), kt, best + 1);
      },
      loopOut: function(k, n) { return [px.loopOut(k, n), py.loopOut(k, n)]; },
      loopIn: function(k, n) { return [px.loopIn(k, n), py.loopIn(k, n)]; },
      loop_out: function(k, n) { return [px.loopOut(k, n), py.loopOut(k, n)]; },
      loop_in: function(k, n) { return [px.loopIn(k, n), py.loopIn(k, n)]; },
      wiggle: function(f, a, o, m, tArg) { return [px.wiggle(f, a, o, m, tArg), py.wiggle(f, a, o, m, tArg)]; }
    };
    Object.defineProperty(sp, 'value', { get: function() { return evalSplit(time); }, set: function() {}, enumerable: true });
    Object.defineProperty(sp, 'velocity', { get: function() { return velSplit(time); }, enumerable: true });
    Object.defineProperty(sp, 'speed', { get: function() { return length(velSplit(time)); }, enumerable: true });
    Object.defineProperty(sp, 'length', {
      get: function() { var v = evalSplit(time); return __va_isArr(v) ? v.length : 1; },
      enumerable: false
    });
    [0, 1, 2, 3].forEach(function(idx) {
      Object.defineProperty(sp, idx, {
        get: function() { var v = evalSplit(time); return __va_isArr(v) ? v[idx] : (idx === 0 ? v : undefined); },
        enumerable: false
      });
    });
    return sp;
  }
  var kfs = def.kfs || [];
  var metaKfs = def.orig_kfs || kfs;
  var staticVal = def.val;
  var metaStaticVal = (def.orig_val !== undefined) ? def.orig_val : staticVal;
  function evalList(list, fallbackVal, t) {
    if (list.length === 0) return __va_clone(fallbackVal);
    if (list.length === 1 || t <= list[0].t) return __va_clone(list[0].v);
    var last = list[list.length - 1];
    if (t >= last.t) return __va_clone(last.v);
    for (var i = 0; i < list.length - 1; i++) {
      var a = list[i], b = list[i + 1];
      if (t <= b.t) {
        if (a.h) return t >= b.t ? __va_clone(b.v) : __va_clone(a.v);
        var span = b.t - a.t;
        var raw = span > 1e-9 ? (t - a.t) / span : 1;
        if (a.sp && __va_isArr(a.v) && __va_isArr(b.v) && a.v.length >= 2 && b.v.length >= 2) {
          var tf = (a.cb && a.cb.length > 0 && __va_isArr(a.cb[0]))
            ? __va_cubicY(raw, a.cb[0][0], a.cb[0][1], a.cb[0][2], a.cb[0][3])
            : raw;
          return __va_spatialCubic(a.v, a.sp[0], b.v, a.sp[1], tf);
        }
        if (a.cb && __va_isArr(a.v) && __va_isArr(b.v) && a.cb.length > 0 && __va_isArr(a.cb[0])) {
          var n = Math.min(a.v.length, b.v.length), out = [];
          for (var c = 0; c < n; c++) {
            var seg = a.cb[Math.min(c, a.cb.length - 1)];
            var fc = __va_cubicY(raw, seg[0], seg[1], seg[2], seg[3]);
            out.push(a.v[c] + (b.v[c] - a.v[c]) * fc);
          }
          return out;
        }
        var f = (a.cb && a.cb.length > 0 && __va_isArr(a.cb[0]))
          ? __va_cubicY(raw, a.cb[0][0], a.cb[0][1], a.cb[0][2], a.cb[0][3])
          : raw;
        return __va_lerpVal(a.v, b.v, f);
      }
    }
    return __va_clone(last.v);
  }
  function evalBase(t) { return evalList(kfs, staticVal, t); }
  function evalRaw(t) { return evalList(metaKfs, metaStaticVal, t); }
  function velAt(t) {
    var dt = 1e-3;
    return div(sub(evalBase(t + dt), evalBase(t - dt)), 2 * dt);
  }
  var prop = {
    __va_prop: true,
    numKeys: metaKfs.length,
    valueOf: function() { return evalBase(time); },
    valueAtTime: evalBase,
    __va_rawAt: evalRaw,
    velocityAtTime: velAt,
    speedAtTime: function(t) { return length(velAt(t)); },
    key: function(idx) {
      var k = metaKfs[Math.max(0, Math.min(metaKfs.length - 1, (idx | 0) - 1))];
      return k ? __va_makeKey(__va_clone(k.v), k.t, idx | 0) : __va_makeKey(__va_clone(staticVal), 0, 0);
    },
    nearestKey: function(t) {
      if (metaKfs.length === 0) return __va_makeKey(__va_clone(staticVal), 0, 0);
      var best = 0, bestD = Math.abs(metaKfs[0].t - t);
      for (var i = 1; i < metaKfs.length; i++) {
        var d = Math.abs(metaKfs[i].t - t);
        if (d < bestD) { bestD = d; best = i; }
      }
      return __va_makeKey(__va_clone(metaKfs[best].v), metaKfs[best].t, best + 1);
    },
    loopOut: function(kind, numKfs) {
      if (kfs.length < 2) return evalBase(time);
      var mode = String(kind || 'cycle').toLowerCase();
      var n = (numKfs && numKfs > 0) ? Math.min(kfs.length - 1, numKfs | 0) : (kfs.length - 1);
      var i0 = kfs.length - 1 - n;
      var t0 = kfs[i0].t, t1 = kfs[kfs.length - 1].t, dur = t1 - t0;
      if (time <= t1 || dur <= 1e-9) return evalBase(time);
      var elapsed = time - t1;
      if (mode === 'continue') {
        var vEnd = velAt(t1 - 1e-3);
        return add(kfs[kfs.length - 1].v, mul(vEnd, elapsed));
      }
      var cycles = Math.floor(elapsed / dur);
      var rem = elapsed - cycles * dur;
      if (mode === 'pingpong') {
        var rev = (cycles % 2) === 0;
        return evalBase(rev ? (t1 - rem) : (t0 + rem));
      }
      if (mode === 'offset') {
        var delta = sub(kfs[kfs.length - 1].v, kfs[i0].v);
        return add(evalBase(t0 + rem), mul(delta, cycles + 1));
      }
      return evalBase(t0 + rem);
    },
    loopIn: function(kind, numKfs) {
      if (kfs.length < 2) return evalBase(time);
      var mode = String(kind || 'cycle').toLowerCase();
      var n = (numKfs && numKfs > 0) ? Math.min(kfs.length - 1, numKfs | 0) : (kfs.length - 1);
      var t0 = kfs[0].t, t1 = kfs[n].t, dur = t1 - t0;
      if (time >= t0 || dur <= 1e-9) return evalBase(time);
      var before = t0 - time;
      if (mode === 'continue') {
        var vStart = velAt(t0 + 1e-3);
        return sub(kfs[0].v, mul(vStart, before));
      }
      var cycles = Math.floor(before / dur);
      var rem = before - cycles * dur;
      if (mode === 'pingpong') {
        var fwd = (cycles % 2) === 0;
        return evalBase(fwd ? (t0 + rem) : (t1 - rem));
      }
      if (mode === 'offset') {
        var delta = sub(kfs[n].v, kfs[0].v);
        return sub(evalBase(t1 - rem), mul(delta, cycles + 1));
      }
      return evalBase(t1 - rem);
    },
    wiggle: function(freq, amp, octaves, ampMult, tArg) {
      var f = (freq === undefined || freq === null) ? 1 : Number(freq);
      var a = (amp === undefined || amp === null) ? 0 : Number(amp);
      var oct = Math.max(1, Math.min(8, ((octaves === undefined || octaves === null) ? 1 : octaves) | 0));
      var mult = (ampMult !== undefined && ampMult !== null) ? Number(ampMult) : 0.5;
      var t = (tArg !== undefined) ? Number(tArg) : time;
      var base = evalBase(t);
      if (__va_isArr(base)) {
        return base.map(function(v, ch) {
          var off = 0, cf = f, ca = a;
          for (var o = 0; o < oct; o++) {
            off += __va_noise1(t * cf, ch * 17 + o * 31 + 1) * ca;
            cf *= 2; ca *= mult;
          }
          return v + off;
        });
      }
      var off = 0, cf = f, ca = a;
      for (var o = 0; o < oct; o++) {
        off += __va_noise1(t * cf, o * 31 + 1) * ca;
        cf *= 2; ca *= mult;
      }
      return Number(base) + off;
    }
  };
  Object.defineProperty(prop, 'value', {
    get: function() { return evalBase(time); },
    set: function() {},
    enumerable: true
  });
  Object.defineProperty(prop, 'velocity', {
    get: function() { return velAt(time); },
    enumerable: true
  });
  Object.defineProperty(prop, 'speed', {
    get: function() { return length(velAt(time)); },
    enumerable: true
  });
  prop.loop_out = prop.loopOut;
  prop.loop_in = prop.loopIn;
  Object.defineProperty(prop, 'length', {
    get: function() { var v = evalBase(time); return __va_isArr(v) ? v.length : 1; },
    enumerable: false
  });
  [0, 1, 2, 3].forEach(function(idx) {
    Object.defineProperty(prop, idx, {
      get: function() { var v = evalBase(time); return __va_isArr(v) ? v[idx] : (idx === 0 ? v : undefined); },
      enumerable: false
    });
  });
  prop.points = function(t) {
    var sh = evalBase(t !== undefined ? t : time);
    return (sh && __va_isArr(sh.v)) ? sh.v.map(function(p) { return p.slice(); }) : [];
  };
  prop.inTangents = function(t) {
    var sh = evalBase(t !== undefined ? t : time);
    return (sh && __va_isArr(sh.i)) ? sh.i.map(function(p) { return p.slice(); }) : [];
  };
  prop.outTangents = function(t) {
    var sh = evalBase(t !== undefined ? t : time);
    return (sh && __va_isArr(sh.o)) ? sh.o.map(function(p) { return p.slice(); }) : [];
  };
  prop.isClosed = function() {
    var sh = evalBase(time);
    return !!(sh && sh.c);
  };
  prop.createPath = createPath;
  prop.pointOnPath = function(perc, t) {
    return __va_samplePath(evalBase(t !== undefined ? t : time), perc, 0);
  };
  prop.tangentOnPath = function(perc, t) {
    return __va_samplePath(evalBase(t !== undefined ? t : time), perc, 1);
  };
  prop.normalOnPath = function(perc, t) {
    return __va_samplePath(evalBase(t !== undefined ? t : time), perc, 2);
  };
  prop.propertyGroup = function(level) {
    var n = (level === undefined || level === null) ? 1 : (level | 0);
    var cur = prop;
    for (var i = 0; i < n; i++) {
      if (cur && cur.__va_parent) cur = cur.__va_parent;
      else return __va_dummyGroup();
    }
    return cur || __va_dummyGroup();
  };
  return prop;
}
function createPath(points, inTangents, outTangents, isClosed) {
  var pts = __va_isArr(points) ? points.map(function(p) { return [Number(p[0]) || 0, Number(p[1]) || 0]; }) : [];
  var n = pts.length;
  var ins = [], outs = [];
  for (var i = 0; i < n; i++) {
    var ip = (__va_isArr(inTangents) && __va_isArr(inTangents[i])) ? [Number(inTangents[i][0]) || 0, Number(inTangents[i][1]) || 0] : [0, 0];
    var op = (__va_isArr(outTangents) && __va_isArr(outTangents[i])) ? [Number(outTangents[i][0]) || 0, Number(outTangents[i][1]) || 0] : [0, 0];
    ins.push(ip);
    outs.push(op);
  }
  return { v: pts, i: ins, o: outs, c: isClosed === undefined ? true : !!isClosed };
}
function __va_samplePath(sh, perc, mode) {
  if (!sh || !__va_isArr(sh.v) || sh.v.length === 0) return [0, 0];
  var v = sh.v, it = sh.i || [], ot = sh.o || [], closed = !!sh.c;
  var n = v.length;
  if (n === 1) return mode === 0 ? [v[0][0], v[0][1]] : (mode === 1 ? [1, 0] : [0, 1]);
  var segCount = closed ? n : (n - 1);
  var STEPS = 16;
  var segLens = [], total = 0;
  function evalCubic(p0, p1, p2, p3, s) {
    var u = 1 - s;
    var b0 = u * u * u, b1 = 3 * u * u * s, b2 = 3 * u * s * s, b3 = s * s * s;
    return [
      b0 * p0[0] + b1 * p1[0] + b2 * p2[0] + b3 * p3[0],
      b0 * p0[1] + b1 * p1[1] + b2 * p2[1] + b3 * p3[1]
    ];
  }
  function evalDeriv(p0, p1, p2, p3, s) {
    var u = 1 - s;
    var dx = 3 * u * u * (p1[0] - p0[0]) + 6 * u * s * (p2[0] - p1[0]) + 3 * s * s * (p3[0] - p2[0]);
    var dy = 3 * u * u * (p1[1] - p0[1]) + 6 * u * s * (p2[1] - p1[1]) + 3 * s * s * (p3[1] - p2[1]);
    return [dx, dy];
  }
  var segs = [];
  for (var si = 0; si < segCount; si++) {
    var a = si, b = (si + 1) % n;
    var p0 = v[a], p3 = v[b];
    var o0 = ot[a] || [0, 0], i1 = it[b] || [0, 0];
    var p1 = [p0[0] + o0[0], p0[1] + o0[1]];
    var p2 = [p3[0] + i1[0], p3[1] + i1[1]];
    var cum = [0], prev = p0, slen = 0;
    for (var k = 1; k <= STEPS; k++) {
      var cur = evalCubic(p0, p1, p2, p3, k / STEPS);
      slen += Math.hypot(cur[0] - prev[0], cur[1] - prev[1]);
      cum.push(slen);
      prev = cur;
    }
    segs.push({ p0: p0, p1: p1, p2: p2, p3: p3, cum: cum, len: slen });
    segLens.push(slen);
    total += slen;
  }
  if (total <= 1e-9) return mode === 0 ? [v[0][0], v[0][1]] : (mode === 1 ? [1, 0] : [0, 1]);
  var uPerc = Number(__va_val(perc));
  if (!isFinite(uPerc)) uPerc = 0;
  if (closed) { uPerc = ((uPerc % 1) + 1) % 1; }
  else { uPerc = Math.max(0, Math.min(1, uPerc)); }
  var target = uPerc * total;
  var acc = 0, chosen = segs[segs.length - 1], localDist = chosen.len;
  for (var si = 0; si < segs.length; si++) {
    if (acc + segs[si].len >= target || si === segs.length - 1) {
      chosen = segs[si];
      localDist = Math.max(0, Math.min(chosen.len, target - acc));
      break;
    }
    acc += segs[si].len;
  }
  var sVal = 0;
  if (chosen.len > 1e-9) {
    var lo = 0, hi = STEPS;
    while (lo + 1 < hi) {
      var mid = (lo + hi) >> 1;
      if (chosen.cum[mid] < localDist) lo = mid; else hi = mid;
    }
    var dSeg = chosen.cum[hi] - chosen.cum[lo];
    var frac = dSeg > 1e-9 ? (localDist - chosen.cum[lo]) / dSeg : 0;
    sVal = (lo + frac) / STEPS;
  }
  if (mode === 0) return evalCubic(chosen.p0, chosen.p1, chosen.p2, chosen.p3, sVal);
  var dv = evalDeriv(chosen.p0, chosen.p1, chosen.p2, chosen.p3, sVal);
  var dl = Math.hypot(dv[0], dv[1]);
  if (dl <= 1e-9) {
    dv = [chosen.p3[0] - chosen.p0[0], chosen.p3[1] - chosen.p0[1]];
    dl = Math.hypot(dv[0], dv[1]);
  }
  var tx = dl > 1e-9 ? dv[0] / dl : 1, ty = dl > 1e-9 ? dv[1] / dl : 0;
  return mode === 1 ? [tx, ty] : [-ty, tx];
}
function __va_dummyProp() {
  var p = __va_makeProp({ val: 0, kfs: [] });
  return p;
}
function __va_dummyGroup() {
  var fn = function() { return __va_dummyGroup(); };
  fn.content = fn;
  fn.effect = fn;
  fn.mask = fn;
  fn.path = __va_dummyProp();
  fn.maskPath = fn.path;
  fn.value = 0;
  fn.valueOf = function() { return 0; };
  fn.valueAtTime = function() { return 0; };
  fn.numProperties = 0;
  Object.defineProperty(fn, 'name', { value: '', writable: true, configurable: true });
  fn._name = '';
  fn.propertyGroup = function() { return __va_dummyGroup(); };
  return fn;
}
function __va_makeGroup(def, parentGrp) {
  var children = [];
  var byName = {};
  var byIx = {};
  var grp = function(key) {
    if (key === 'Contents' || key === 'ADBE Vectors Group') return grp;
    if (typeof key === 'number') {
      var idx = key | 0;
      if (byIx[idx]) return byIx[idx];
      if (idx >= 1 && idx <= children.length) return children[idx - 1];
      return __va_dummyGroup();
    }
    if (byName[key]) return byName[key];
    return __va_dummyGroup();
  };
  Object.defineProperty(grp, 'name', { value: def.nm || '', configurable: true });
  grp._name = def.nm || '';
  grp.matchName = def.mn || '';
  grp.__va_parent = parentGrp || null;
  grp.content = grp;
  grp.propertyGroup = function(level) {
    var n = (level === undefined || level === null) ? 1 : (level | 0);
    var cur = grp;
    for (var i = 0; i < n; i++) {
      if (cur && cur.__va_parent) cur = cur.__va_parent;
      else return __va_dummyGroup();
    }
    return cur || __va_dummyGroup();
  };
  function reg(item, nm, mn, ix) {
    children.push(item);
    if (nm && !byName[nm]) byName[nm] = item;
    if (mn && !byName[mn]) byName[mn] = item;
    if (ix && !byIx[ix]) byIx[ix] = item;
  }
  if (def.items) {
    for (var i = 0; i < def.items.length; i++) {
      var it = def.items[i];
      var sub = __va_makeGroup(it, grp);
      reg(sub, it.nm, it.mn, it.ix);
    }
  }
  if (def.props) {
    for (var j = 0; j < def.props.length; j++) {
      var pd = def.props[j];
      var pr = __va_makeProp(pd.def);
      pr.__va_parent = grp;
      Object.defineProperty(pr, 'name', { value: pd.nm || '', writable: true, configurable: true });
      pr._name = pd.nm || '';
      reg(pr, pd.nm, pd.mn, pd.ix);
      if (pd.alias) grp[pd.alias] = pr;
    }
  }
  if (def.tr) {
    var trGrp = __va_makeGroup(def.tr, grp);
    grp.transform = trGrp;
    reg(trGrp, 'Transform', 'ADBE Vector Transform Group', def.tr.ix);
  }
  grp.numProperties = children.length;
  return grp;
}
function __va_mulMat(a, b) {
  return [
    a[0] * b[0] + a[2] * b[1],
    a[1] * b[0] + a[3] * b[1],
    a[0] * b[2] + a[2] * b[3],
    a[1] * b[2] + a[3] * b[3],
    a[0] * b[4] + a[2] * b[5] + a[4],
    a[1] * b[4] + a[3] * b[5] + a[5]
  ];
}
function __va_localMat(lyr, t) {
  var a = lyr.transform.anchorPoint.valueAtTime(t);
  var p = lyr.transform.position.valueAtTime(t);
  var s = lyr.transform.scale.valueAtTime(t);
  var r = Number(lyr.transform.rotation.valueAtTime(t)) * Math.PI / 180;
  var ax = __va_isArr(a) ? (a[0] || 0) : 0, ay = __va_isArr(a) ? (a[1] || 0) : 0;
  var px = __va_isArr(p) ? (p[0] || 0) : 0, py = __va_isArr(p) ? (p[1] || 0) : 0;
  var sx = (__va_isArr(s) ? (s[0] !== undefined ? s[0] : 100) : 100) / 100;
  var sy = (__va_isArr(s) ? (s[1] !== undefined ? s[1] : 100) : 100) / 100;
  var c = Math.cos(r), sn = Math.sin(r);
  var m0 = c * sx, m1 = sn * sx, m2 = -sn * sy, m3 = c * sy;
  var tx = px - (m0 * ax + m2 * ay);
  var ty = py - (m1 * ax + m3 * ay);
  return [m0, m1, m2, m3, tx, ty];
}
function __va_worldMat(lyr, t, depth) {
  var m = __va_localMat(lyr, t);
  if (lyr.hasParent && lyr.parent && (depth || 0) < 32) {
    return __va_mulMat(__va_worldMat(lyr.parent, t, (depth || 0) + 1), m);
  }
  return m;
}
function __va_applyMat(m, pt) {
  var x = Number(pt[0]) || 0, y = Number(pt[1]) || 0;
  var rx = m[0] * x + m[2] * y + m[4];
  var ry = m[1] * x + m[3] * y + m[5];
  return pt.length >= 3 ? [rx, ry, Number(pt[2]) || 0] : [rx, ry];
}
function __va_applyInvMat(m, pt) {
  var x = Number(pt[0]) || 0, y = Number(pt[1]) || 0;
  var det = m[0] * m[3] - m[1] * m[2];
  if (!isFinite(det) || Math.abs(det) < 1e-12) return pt.length >= 3 ? [x, y, 0] : [x, y];
  var inv = 1 / det;
  var dx = x - m[4], dy = y - m[5];
  var rx = (m[3] * dx - m[2] * dy) * inv;
  var ry = (-m[1] * dx + m[0] * dy) * inv;
  return pt.length >= 3 ? [rx, ry, Number(pt[2]) || 0] : [rx, ry];
}
function loopOut(kind, n) { return thisProperty.loopOut(kind, n); }
function loopIn(kind, n) { return thisProperty.loopIn(kind, n); }
var loop_out = loopOut, loop_in = loopIn;
Object.defineProperty(globalThis, 'velocity', {
  get: function() { return thisProperty ? thisProperty.velocityAtTime(time) : 0; },
  configurable: true
});
Object.defineProperty(globalThis, 'speed', {
  get: function() { return thisProperty ? thisProperty.speedAtTime(time) : 0; },
  configurable: true
});
function wiggle(freq, amp, octaves, ampMult, tArg) { return thisProperty.wiggle(freq, amp, octaves, ampMult, tArg); }
function valueAtTime(t) { return thisProperty.valueAtTime(t); }
function velocityAtTime(t) { return thisProperty.velocityAtTime(t); }
function speedAtTime(t) { return thisProperty.speedAtTime(t); }
function key(i) { return thisProperty.key(i); }
function nearestKey(t) { return thisProperty.nearestKey(t); }
function effect(k) { return thisLayer.effect(k); }
function content(k) { return thisLayer.content(k); }
function mask(k) { return thisLayer.mask(k); }
function toComp(pt, t) { return thisLayer.toComp(pt, t); }
function fromComp(pt, t) { return thisLayer.fromComp(pt, t); }
function fromCompToSurface(pt, t) { return thisLayer.fromCompToSurface(pt, t); }
function toWorld(pt, t) { return thisLayer.toComp(pt, t); }
function fromWorld(pt, t) { return thisLayer.fromComp(pt, t); }
function comp(name) { return __va_comps[name] || thisComp; }
function mod(a, b) {
  a = __va_val(a); b = __va_val(b);
  return Number(a) % Number(b);
}
function $bm_neg(a) {
  a = __va_val(a);
  return __va_isArr(a) ? a.map(function(x) { return -Number(x); }) : -Number(a);
}
var sum = add;
var $bm_sum = add, $bm_sub = sub, $bm_mul = mul, $bm_div = div, $bm_mod = mod;
var $bm_isInstanceOfArray = Array.isArray;
var __va_comps = {};
var thisComp = null, thisLayer = null, hasParent = false, parent = null, transform = null, anchorPoint = null, position = null, scale = null, rotation = null, opacity = null, xPosition = null, yPosition = null, thisProperty = null, time = 0, value = 0, index = 1, numKeys = 0, inPoint = 0, outPoint = 0, startTime = 0;
function __va_buildComp(rawLayers, w, h, dur, fd) {
  var byInd = {};
  var layers = rawLayers.map(function(raw) {
    var tr = {
      position: __va_makeProp(raw.tr.position),
      anchorPoint: __va_makeProp(raw.tr.anchorPoint),
      scale: __va_makeProp(raw.tr.scale),
      rotation: __va_makeProp(raw.tr.rotation),
      opacity: __va_makeProp(raw.tr.opacity)
    };
    if (tr.position.__va_xProp) {
      tr.xPosition = tr.position.__va_xProp;
      tr.yPosition = tr.position.__va_yProp;
    }
    var efs = raw.effects.map(function(e) {
      var ps = e.params.map(function(p) {
        return { nm: p.nm, mn: p.mn, ix: p.ix, layerRef: !!p.layerRef, prop: __va_makeProp(p.def) };
      });
      function resolveParam(item) {
        if (item.layerRef) {
          var lid = Number(item.prop.valueAtTime(time));
          if (!isFinite(lid) || lid <= 0) return null;
          return byInd[lid] || null;
        }
        return item.prop;
      }
      var fn = function(key) {
        if (typeof key === 'number') {
          var k = key | 0;
          for (var j = 0; j < ps.length; j++) if (ps[j].ix === k) return resolveParam(ps[j]);
          return ps[Math.max(0, k - 1)] ? resolveParam(ps[Math.max(0, k - 1)]) : __va_dummyProp();
        }
        for (var i = 0; i < ps.length; i++) if (ps[i].nm === key || (ps[i].mn && ps[i].mn === key)) return resolveParam(ps[i]);
        return ps.length > 0 ? resolveParam(ps[0]) : __va_dummyProp();
      };
      for (var i = 0; i < ps.length; i++) {
        ps[i].prop.__va_parent = fn;
        Object.defineProperty(ps[i].prop, 'name', { value: ps[i].nm || '', writable: true, configurable: true });
        ps[i].prop._name = ps[i].nm;
      }
      fn.nm = e.nm;
      Object.defineProperty(fn, 'name', { value: e.nm || '', configurable: true });
      fn._name = e.nm || '';
      fn.mn = e.mn;
      return fn;
    });
    var efLookup = function(key) {
      if (typeof key === 'number') return efs[Math.max(0, (key | 0) - 1)] || __va_dummyGroup();
      for (var i = 0; i < efs.length; i++) if (efs[i].nm === key || (efs[i].mn && efs[i].mn === key)) return efs[i];
      return __va_dummyGroup();
    };
    var shapesGrp = raw.shapes ? __va_makeGroup(raw.shapes, null) : __va_dummyGroup();
    var masksGrp = raw.masks ? __va_makeGroup(raw.masks, null) : __va_dummyGroup();
    var trLookup = function(key) {
      if (key === 'Position' || key === 'ADBE Position' || key === 2) return tr.position;
      if (key === 'Anchor Point' || key === 'ADBE Anchor Point' || key === 1) return tr.anchorPoint;
      if (key === 'Scale' || key === 'ADBE Scale' || key === 6) return tr.scale;
      if (key === 'Rotation' || key === 'ADBE Rotate Z' || key === 10) return tr.rotation;
      if (key === 'Opacity' || key === 'ADBE Opacity' || key === 11) return tr.opacity;
      return __va_dummyProp();
    };
    trLookup.position = tr.position;
    trLookup.anchorPoint = tr.anchorPoint;
    trLookup.scale = tr.scale;
    trLookup.rotation = tr.rotation;
    trLookup.opacity = tr.opacity;
    if (tr.xPosition) { trLookup.xPosition = tr.xPosition; trLookup.yPosition = tr.yPosition; }
    var lyr = function(key) {
      if (key === 'ADBE Root Vectors Group' || key === 'Contents' || key === 2) return shapesGrp;
      if (key === 'ADBE Effect Parade' || key === 'Effects' || key === 4) return efLookup;
      if (key === 'ADBE Transform Group' || key === 'Transform' || key === 6) return trLookup;
      if (key === 'ADBE Mask Parade' || key === 'Masks' || key === 1) return masksGrp;
      var s = shapesGrp(key);
      if (s && s.numProperties > 0) return s;
      return efLookup(key);
    };
    lyr.index = raw.index;
    lyr.__va_parentInd = raw.parent;
    lyr.hasParent = false;
    lyr.parent = null;
    Object.defineProperty(lyr, 'name', { value: raw.name || '', configurable: true });
    lyr._name = raw.name || '';
    lyr.inPoint = raw.inPoint;
    lyr.outPoint = raw.outPoint;
    lyr.startTime = raw.startTime;
    lyr.width = raw.width;
    lyr.height = raw.height;
    lyr.transform = trLookup;
    lyr.position = tr.position;
    lyr.xPosition = tr.xPosition;
    lyr.yPosition = tr.yPosition;
    lyr.anchorPoint = tr.anchorPoint;
    lyr.scale = tr.scale;
    lyr.rotation = tr.rotation;
    lyr.opacity = tr.opacity;
    lyr.effect = efLookup;
    lyr.content = shapesGrp;
    lyr.mask = masksGrp;
    lyr.toComp = function(pt, t) {
      var tt = t !== undefined ? t : time;
      return __va_applyMat(__va_worldMat(lyr, tt, 0), __va_val(pt) || [0, 0]);
    };
    lyr.fromComp = function(pt, t) {
      var tt = t !== undefined ? t : time;
      return __va_applyInvMat(__va_worldMat(lyr, tt, 0), __va_val(pt) || [0, 0]);
    };
    lyr.fromCompToSurface = lyr.fromComp;
    lyr.toWorld = lyr.toComp;
    lyr.fromWorld = lyr.fromComp;
    return lyr;
  });
  for (var li = 0; li < layers.length; li++) {
    if (byInd[layers[li].index] === undefined) byInd[layers[li].index] = layers[li];
  }
  for (var li = 0; li < layers.length; li++) {
    var pind = layers[li].__va_parentInd;
    if (pind !== null && pind !== undefined && byInd[pind]) {
      layers[li].hasParent = true;
      layers[li].parent = byInd[pind];
    }
  }
  return {
    __va_layers: layers,
    width: w,
    height: h,
    duration: dur,
    frameDuration: fd,
    numLayers: layers.length,
    layer: function(key) {
      if (typeof key === 'number') {
        if (!isFinite(key)) throw new Error('Invalid layer index');
        if (byInd[key]) return byInd[key];
        return layers[Math.max(0, Math.min(layers.length - 1, (key | 0) - 1))];
      }
      for (var i = 0; i < layers.length; i++) if (layers[i]._name === key) return layers[i];
      return layers[0] || __va_dummyGroup();
    }
  };
}
"#;

/// Evaluates all Lottie `"x"` JS expressions ahead-of-time into standard keyframed properties.
///
/// Fast-paths without cloning when the document contains no non-empty `"x"` expression fields.
pub(crate) fn preprocess_lottie_expressions(doc: &Value) -> Result<Cow<'_, Value>, CompileError> {
    if !contains_expression(doc) {
        return Ok(Cow::Borrowed(doc));
    }

    let mut owned = doc.clone();
    let w = f64_field(owned.get("w")).unwrap_or(512.0).max(1.0);
    let h = f64_field(owned.get("h")).unwrap_or(512.0).max(1.0);
    let fr = f64_field(owned.get("fr"))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(60.0);
    let ip = f64_field(owned.get("ip")).unwrap_or(0.0);
    let op = f64_field(owned.get("op")).unwrap_or(ip);

    let root_comp = CompEnv { w, h, fr, ip, op };

    // Collect precomp dimensions declared on referencing `ty == 0` layers across the root
    // composition and any nested precomps, used when an asset omits `w`/`h`.
    let mut precomp_layer_dims: std::collections::HashMap<String, (Option<f64>, Option<f64>)> =
        std::collections::HashMap::new();
    let mut collect_precomp_dims = |layers: &[Value]| {
        for layer in layers {
            if layer.get("ty").and_then(Value::as_i64) != Some(0) {
                continue;
            }
            let Some(ref_id) = layer.get("refId").and_then(Value::as_str) else {
                continue;
            };
            let lw = f64_field(layer.get("w")).filter(|v| v.is_finite() && *v > 0.0);
            let lh = f64_field(layer.get("h")).filter(|v| v.is_finite() && *v > 0.0);
            if lw.is_some() || lh.is_some() {
                let entry = precomp_layer_dims
                    .entry(ref_id.to_owned())
                    .or_insert((None, None));
                if entry.0.is_none() {
                    entry.0 = lw;
                }
                if entry.1.is_none() {
                    entry.1 = lh;
                }
            }
        }
    };
    if let Some(layers) = owned.get("layers").and_then(Value::as_array) {
        collect_precomp_dims(layers);
    }
    if let Some(assets) = owned.get("assets").and_then(Value::as_array) {
        for asset in assets {
            if let Some(layers) = asset.get("layers").and_then(Value::as_array) {
                collect_precomp_dims(layers);
            }
        }
    }

    // Build a snapshot of all compositions only when some expression references `comp(...)`.
    let mut all_exprs = Vec::new();
    collect_expr_strings(&owned, &mut all_exprs);
    let comp_exprs: Vec<&String> = all_exprs
        .iter()
        .filter(|e| contains_js_ident(e, "comp"))
        .collect();
    let external_comps_js = if comp_exprs.is_empty() {
        String::new()
    } else {
        let ext_shapes = comp_exprs.iter().any(|e| expr_needs_shapes(e));
        let ext_masks = comp_exprs.iter().any(|e| expr_needs_masks(e));
        let mut comp_snapshots: Vec<(Vec<String>, CompEnv, Vec<Value>)> = Vec::new();
        if let Some(root_layers) = owned.get("layers").and_then(Value::as_array) {
            let mut keys = Vec::new();
            if let Some(nm) = owned.get("nm").and_then(Value::as_str)
                && !nm.is_empty()
            {
                keys.push(nm.to_owned());
            }
            comp_snapshots.push((keys, root_comp, root_layers.clone()));
        }
        if let Some(assets) = owned.get("assets").and_then(Value::as_array) {
            for asset in assets {
                if let Some(layers) = asset.get("layers").and_then(Value::as_array) {
                    let ref_dims = asset
                        .get("id")
                        .and_then(Value::as_str)
                        .and_then(|id| precomp_layer_dims.get(id))
                        .copied();
                    let aw = f64_field(asset.get("w"))
                        .or_else(|| ref_dims.and_then(|d| d.0))
                        .unwrap_or(root_comp.w)
                        .max(1.0);
                    let ah = f64_field(asset.get("h"))
                        .or_else(|| ref_dims.and_then(|d| d.1))
                        .unwrap_or(root_comp.h)
                        .max(1.0);
                    let afr = f64_field(asset.get("fr"))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(root_comp.fr);
                    let (aip, aop) = precomp_time_window(layers, &root_comp);
                    let pre_comp = CompEnv {
                        w: aw,
                        h: ah,
                        fr: afr,
                        ip: aip,
                        op: aop,
                    };
                    let mut keys = Vec::new();
                    if let Some(nm) = asset.get("nm").and_then(Value::as_str)
                        && !nm.is_empty()
                    {
                        keys.push(nm.to_owned());
                    }
                    if let Some(id) = asset.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        keys.push(id.to_owned());
                    }
                    comp_snapshots.push((keys, pre_comp, layers.clone()));
                }
            }
        }
        build_external_comps_js(&comp_snapshots, ext_shapes, ext_masks)
    };

    // Evaluate precomp assets using each precomp's own dimensions and local time range.
    if let Some(assets) = owned.get_mut("assets").and_then(Value::as_array_mut) {
        for asset in assets {
            let ref_dims = asset
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| precomp_layer_dims.get(id))
                .copied();
            let aw = f64_field(asset.get("w"))
                .or_else(|| ref_dims.and_then(|d| d.0))
                .unwrap_or(root_comp.w)
                .max(1.0);
            let ah = f64_field(asset.get("h"))
                .or_else(|| ref_dims.and_then(|d| d.1))
                .unwrap_or(root_comp.h)
                .max(1.0);
            let afr = f64_field(asset.get("fr"))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(root_comp.fr);
            if let Some(layers) = asset.get_mut("layers").and_then(Value::as_array_mut) {
                let (aip, aop) = precomp_time_window(layers, &root_comp);
                let pre_comp = CompEnv {
                    w: aw,
                    h: ah,
                    fr: afr,
                    ip: aip,
                    op: aop,
                };
                eval_layers(layers, &pre_comp, &external_comps_js)?;
            }
        }
    }

    if let Some(layers) = owned.get_mut("layers").and_then(Value::as_array_mut) {
        eval_layers(layers, &root_comp, &external_comps_js)?;
    }

    Ok(Cow::Owned(owned))
}

fn precomp_time_window(layers: &[Value], root: &CompEnv) -> (f64, f64) {
    let mut min_ip = f64::INFINITY;
    let mut max_op = f64::NEG_INFINITY;
    for l in layers {
        if let Some(lip) = f64_field(l.get("ip")) {
            min_ip = min_ip.min(lip);
        }
        if let Some(lop) = f64_field(l.get("op")) {
            max_op = max_op.max(lop);
        }
    }
    if min_ip.is_finite() && max_op.is_finite() && max_op >= min_ip {
        (min_ip, max_op)
    } else {
        (0.0, (root.op - root.ip).max(0.0))
    }
}

fn format_js_error(ctx: &Ctx<'_>, prefix: &str, err: rquickjs::Error) -> CompileError {
    if matches!(err, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        if let Some(exc) = caught.as_exception() {
            let msg = exc.message().unwrap_or_else(|| "JS exception".to_owned());
            return CompileError::InvalidLottie(format!("{prefix}: {msg}"));
        }
    }
    CompileError::InvalidLottie(format!("{prefix}: {err}"))
}

fn sloppy_eval_options() -> EvalOptions {
    let mut opts = EvalOptions::default();
    opts.strict = false;
    opts
}

fn eval_sloppy<'js, V: rquickjs::FromJs<'js>, S: Into<Vec<u8>>>(
    js: &Ctx<'js>,
    source: S,
) -> rquickjs::Result<V> {
    js.eval_with_options(source, sloppy_eval_options())
}

fn new_expr_runtime() -> Result<(Runtime, Context, Arc<AtomicUsize>), CompileError> {
    let rt = Runtime::new().map_err(|e| {
        CompileError::InvalidLottie(format!("expression runtime init failed: {e}"))
    })?;
    rt.set_memory_limit(EXPR_MEMORY_LIMIT);
    rt.set_max_stack_size(EXPR_STACK_LIMIT);
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_cb = Arc::clone(&ticks);
    rt.set_interrupt_handler(Some(Box::new(move || {
        ticks_cb.fetch_add(1, Ordering::Relaxed) >= EXPR_INTERRUPT_TICK_LIMIT
    })));
    let ctx = Context::full(&rt).map_err(|e| {
        CompileError::InvalidLottie(format!("expression context init failed: {e}"))
    })?;
    ctx.with(|js| {
        eval_sloppy::<(), _>(&js, AE_SHIM_JS)
            .map_err(|e| format_js_error(&js, "expression runtime init failed", e))
    })?;
    Ok((rt, ctx, ticks))
}

#[derive(Clone, Copy)]
struct CompEnv {
    w: f64,
    h: f64,
    fr: f64,
    ip: f64,
    op: f64,
}

fn contains_expression(v: &Value) -> bool {
    match v {
        Value::Object(map) => {
            if map
                .get("x")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && map.contains_key("k")
            {
                return true;
            }
            map.values().any(contains_expression)
        }
        Value::Array(arr) => arr.iter().any(contains_expression),
        _ => false,
    }
}

fn eval_layers(
    layers: &mut [Value],
    comp: &CompEnv,
    external_comps_js: &str,
) -> Result<(), CompileError> {
    if !layers.iter().any(contains_expression) {
        return Ok(());
    }

    // Keep an immutable pre-bake snapshot so cross-layer `numKeys` / `key()` / `nearestKey()`
    // continue observing the original authored keyframes even after collinear simplification.
    let orig_layers: Vec<Value> = layers.to_vec();
    let mut comp_hold_jumps: Vec<(f64, f64)> = Vec::new();
    for layer in &orig_layers {
        collect_value_hold_jumps(layer, comp, &mut comp_hold_jumps, 0);
    }

    // Topologically order layers by `thisComp.layer(...)` references so arbitrary chains
    // (`A -> B -> C`, including `layer(index + k)`) bake dependencies before dependents.
    let (order, mut dynamic_layers) = topo_order_layers(layers);

    let eval_one_layer = |layers: &mut [Value], layer_pos: usize| -> Result<bool, CompileError> {
        if !contains_expression(&layers[layer_pos]) {
            return Ok(false);
        }
        let ind = layers[layer_pos]
            .get("ind")
            .and_then(Value::as_i64)
            .unwrap_or((layer_pos + 1) as i64);

        // 1+2. Bake `ef` (effect controls) and `ks` (transform properties) in unified
        // intra-layer topological dependency order so effect->effect, transform->effect,
        // effect->transform, and transform->transform references all observe baked values.
        let orig_layer = layers[layer_pos].clone();
        let (intra_order, has_dynamic_intra) = order_intra_layer_props(&orig_layer, ind);
        let max_intra_passes = if has_dynamic_intra {
            intra_order.len().clamp(2, 8)
        } else {
            1
        };
        for pass in 0..max_intra_passes {
            let prev_layer = if has_dynamic_intra {
                Some(layers[layer_pos].clone())
            } else {
                None
            };
            for &node in &intra_order {
                let target_ref: Option<&Value> = match node {
                    IntraProp::Ef(ef_idx) => orig_layer
                        .get("ef")
                        .and_then(Value::as_array)
                        .and_then(|a| a.get(ef_idx)),
                    IntraProp::Ks(key) => orig_layer.get("ks").and_then(|k| k.get(key)),
                    IntraProp::KsPosX => orig_layer
                        .get("ks")
                        .and_then(|k| k.get("p"))
                        .and_then(|p| p.get("x")),
                    IntraProp::KsPosY => orig_layer
                        .get("ks")
                        .and_then(|k| k.get("p"))
                        .and_then(|p| p.get("y")),
                };
                if !target_ref.is_some_and(contains_expression) {
                    continue;
                }
                let comp_setup = build_comp_setup(
                    layers,
                    &orig_layers,
                    comp,
                    target_ref.unwrap(),
                    external_comps_js,
                );
                let mut layer = std::mem::take(&mut layers[layer_pos]);
                match node {
                    IntraProp::Ef(ef_idx) => {
                        if pass > 0
                            && let Some(orig_ef) = orig_layer
                                .get("ef")
                                .and_then(Value::as_array)
                                .and_then(|a| a.get(ef_idx))
                            && let Some(slot) = layer
                                .get_mut("ef")
                                .and_then(Value::as_array_mut)
                                .and_then(|a| a.get_mut(ef_idx))
                        {
                            *slot = orig_ef.clone();
                        }
                        if let Some(item) = layer
                            .get_mut("ef")
                            .and_then(Value::as_array_mut)
                            .and_then(|a| a.get_mut(ef_idx))
                        {
                            let seed = mix_prop_path_hash(
                                mix_prop_path_hash(0x811c_9dc5u32, b"ef"),
                                &(ef_idx as u32).to_le_bytes(),
                            );
                            let parent_grp_js = serialize_single_effect_group_js(item, comp.fr);
                            walk_and_eval_props_seeded(
                                item,
                                comp,
                                &comp_setup,
                                &comp_hold_jumps,
                                layer_pos,
                                ind,
                                seed,
                                Some(&parent_grp_js),
                            )?;
                        }
                    }
                    IntraProp::Ks(key) => {
                        if pass > 0
                            && let Some(orig_ks) = orig_layer.get("ks").and_then(|k| k.get(key))
                            && let Some(slot) = layer.get_mut("ks").and_then(|k| k.get_mut(key))
                        {
                            *slot = orig_ks.clone();
                        }
                        if let Some(prop) = layer.get_mut("ks").and_then(|k| k.get_mut(key)) {
                            let seed = mix_prop_path_hash(
                                mix_prop_path_hash(0x811c_9dc5u32, b"ks"),
                                key.as_bytes(),
                            );
                            walk_and_eval_props_seeded(
                                prop,
                                comp,
                                &comp_setup,
                                &comp_hold_jumps,
                                layer_pos,
                                ind,
                                seed,
                                None,
                            )?;
                        }
                    }
                    IntraProp::KsPosX => {
                        if pass > 0
                            && let Some(orig_x) = orig_layer
                                .get("ks")
                                .and_then(|k| k.get("p"))
                                .and_then(|p| p.get("x"))
                            && let Some(slot) = layer
                                .get_mut("ks")
                                .and_then(|k| k.get_mut("p"))
                                .and_then(|p| p.get_mut("x"))
                        {
                            *slot = orig_x.clone();
                        }
                        if let Some(prop) = layer
                            .get_mut("ks")
                            .and_then(|k| k.get_mut("p"))
                            .and_then(|p| p.get_mut("x"))
                        {
                            let seed = mix_prop_path_hash(
                                mix_prop_path_hash(
                                    mix_prop_path_hash(0x811c_9dc5u32, b"ks"),
                                    b"p",
                                ),
                                b"x",
                            );
                            walk_and_eval_props_seeded(
                                prop,
                                comp,
                                &comp_setup,
                                &comp_hold_jumps,
                                layer_pos,
                                ind,
                                seed,
                                None,
                            )?;
                        }
                    }
                    IntraProp::KsPosY => {
                        if pass > 0
                            && let Some(orig_y) = orig_layer
                                .get("ks")
                                .and_then(|k| k.get("p"))
                                .and_then(|p| p.get("y"))
                            && let Some(slot) = layer
                                .get_mut("ks")
                                .and_then(|k| k.get_mut("p"))
                                .and_then(|p| p.get_mut("y"))
                        {
                            *slot = orig_y.clone();
                        }
                        if let Some(prop) = layer
                            .get_mut("ks")
                            .and_then(|k| k.get_mut("p"))
                            .and_then(|p| p.get_mut("y"))
                        {
                            let seed = mix_prop_path_hash(
                                mix_prop_path_hash(
                                    mix_prop_path_hash(0x811c_9dc5u32, b"ks"),
                                    b"p",
                                ),
                                b"y",
                            );
                            walk_and_eval_props_seeded(
                                prop,
                                comp,
                                &comp_setup,
                                &comp_hold_jumps,
                                layer_pos,
                                ind,
                                seed,
                                None,
                            )?;
                        }
                    }
                }
                layers[layer_pos] = layer;
            }
            if let Some(prev) = prev_layer
                && pass > 0
                && layers[layer_pos] == prev
            {
                break;
            }
        }

        // 3. Bake all remaining properties (`shapes`, etc.) with updated `ef` + `ks` snapshot.
        if contains_expression(&layers[layer_pos]) {
            let comp_setup = build_comp_setup(
                layers,
                &orig_layers,
                comp,
                &layers[layer_pos],
                external_comps_js,
            );
            let mut layer = std::mem::take(&mut layers[layer_pos]);
            walk_and_eval_props(&mut layer, comp, &comp_setup, &comp_hold_jumps, layer_pos, ind)?;
            layers[layer_pos] = layer;
        }
        Ok(has_dynamic_intra)
    };

    for &layer_pos in &order {
        if eval_one_layer(layers, layer_pos)? && layer_pos < dynamic_layers.len() {
            dynamic_layers[layer_pos] = true;
        }
    }

    // Re-evaluate layers with dynamically computed `layer(...)` / `effect(...)` targets
    // (and their transitive dependents) to a bounded fixpoint so multi-hop dynamic chains observe baked values.
    if dynamic_layers.iter().any(|&d| d) {
        let max_passes = layers.len().clamp(1, 8);
        for _ in 0..max_passes {
            let mut changed = false;
            for &layer_pos in &order {
                if dynamic_layers[layer_pos] {
                    let prev = layers[layer_pos].clone();
                    layers[layer_pos] = orig_layers[layer_pos].clone();
                    let _ = eval_one_layer(layers, layer_pos)?;
                    if layers[layer_pos] != prev {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntraProp {
    Ef(usize),
    Ks(&'static str),
    KsPosX,
    KsPosY,
}

fn order_intra_layer_props(layer: &Value, layer_ind: i64) -> (Vec<IntraProp>, bool) {
    const KS_KEYS: [(&str, &[&str]); 7] = [
        ("p", &["position", "xPosition", "yPosition"]),
        ("a", &["anchorPoint"]),
        ("s", &["scale"]),
        ("r", &["rotation"]),
        ("o", &["opacity"]),
        ("sk", &["skew"]),
        ("sa", &["skewAxis"]),
    ];
    let efs: &[Value] = layer
        .get("ef")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let ks_obj = layer.get("ks").and_then(Value::as_object);
    let layer_name = layer.get("nm").and_then(Value::as_str);

    let mut nodes: Vec<IntraProp> = Vec::with_capacity(efs.len() + KS_KEYS.len() + 1);
    for i in 0..efs.len() {
        nodes.push(IntraProp::Ef(i));
    }
    if let Some(obj) = ks_obj {
        for &(k, _) in &KS_KEYS {
            if let Some(prop) = obj.get(k) {
                if k == "p" && prop.get("s").and_then(Value::as_bool) == Some(true) {
                    if prop.get("x").is_some() {
                        nodes.push(IntraProp::KsPosX);
                    }
                    if prop.get("y").is_some() {
                        nodes.push(IntraProp::KsPosY);
                    }
                } else {
                    nodes.push(IntraProp::Ks(k));
                }
            }
        }
    }
    let n = nodes.len();
    if n <= 1 {
        return (nodes, false);
    }

    let mut indeg = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let ef_count = efs.len();
    let mut has_dynamic_intra = false;

    for (i, &node) in nodes.iter().enumerate() {
        let mut exprs = Vec::new();
        match node {
            IntraProp::Ef(ef_idx) => collect_expr_strings(&efs[ef_idx], &mut exprs),
            IntraProp::Ks(k) => {
                if let Some(prop) = ks_obj.and_then(|o| o.get(k)) {
                    collect_expr_strings(prop, &mut exprs);
                }
            }
            IntraProp::KsPosX => {
                if let Some(prop) = ks_obj.and_then(|o| o.get("p")).and_then(|p| p.get("x")) {
                    collect_expr_strings(prop, &mut exprs);
                }
            }
            IntraProp::KsPosY => {
                if let Some(prop) = ks_obj.and_then(|o| o.get("p")).and_then(|p| p.get("y")) {
                    collect_expr_strings(prop, &mut exprs);
                }
            }
        }
        for expr in exprs {
            let clean_expr = strip_js_comments(&expr);
            let (ef_targets, dyn_ef) = extract_referenced_effects(&clean_expr, efs);
            if dyn_ef {
                has_dynamic_intra = true;
            }
            for target_ef in ef_targets {
                if target_ef < ef_count && target_ef != i && !dependents[target_ef].contains(&i) {
                    dependents[target_ef].push(i);
                    indeg[i] += 1;
                }
            }
            let local_expr = strip_cross_layer_refs(&clean_expr, layer_ind, layer_name);
            // Detect dynamic bracket property access such as `thisLayer.transform[expr]` or
            // `thisLayer[expr]` so the bounded fixpoint loop re-evaluates after sibling properties.
            for kw in ["transform", "thisLayer"] {
                let mut s = 0usize;
                while let Some(rel) = local_expr[s..].find(kw) {
                    let pos = s + rel;
                    let after = pos + kw.len();
                    let prev_ok = pos == 0
                        || !matches!(
                            local_expr.as_bytes()[pos - 1],
                            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'$'
                        );
                    if prev_ok
                        && local_expr[after..]
                            .trim_start()
                            .starts_with('[')
                    {
                        has_dynamic_intra = true;
                        break;
                    }
                    s = after;
                }
            }
            for (j, &other) in nodes.iter().enumerate() {
                if j == i {
                    continue;
                }
                let names_opt: Option<&[&str]> = match other {
                    IntraProp::Ef(_) => None,
                    IntraProp::Ks(ok) => KS_KEYS.iter().find(|&&(k, _)| k == ok).map(|&(_, ns)| ns),
                    IntraProp::KsPosX => Some(&["xPosition", "position"]),
                    IntraProp::KsPosY => Some(&["yPosition", "position"]),
                };
                if let Some(names) = names_opt
                    && names.iter().any(|nm| contains_js_ident(&local_expr, nm))
                    && !dependents[j].contains(&i)
                {
                    dependents[j].push(i);
                    indeg[i] += 1;
                }
            }
        }
    }

    let mut ready: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut out = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while !ready.is_empty() {
        ready.sort_unstable();
        let u = ready.remove(0);
        if placed[u] {
            continue;
        }
        placed[u] = true;
        out.push(nodes[u]);
        for &v in &dependents[u] {
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 && !placed[v] {
                ready.push(v);
            }
        }
    }
    for (i, &node) in nodes.iter().enumerate() {
        if !placed[i] {
            out.push(node);
            has_dynamic_intra = true;
        }
    }
    (out, has_dynamic_intra)
}

fn contains_js_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut pos = 0usize;
    while let Some(rel) = haystack[pos..].find(ident) {
        let start = pos + rel;
        let end = start + ident.len();
        let before_ok = start == 0 || !is_id(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_id(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Strips `// ...` and `/* ... */` JavaScript comments while preserving quoted string literals
/// so static dependency analysis never matches commented-out identifiers or malformed calls.
fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = src[i + 1..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            out.push(' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push(' ');
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Removes cross-layer property access chains (`layer(...).transform.position`, `layer(...).opacity`,
/// etc.) targeting OTHER layers from an expression so intra-layer dependency detection does not
/// confuse another layer's property with a same-layer property, while preserving self-layer
/// references such as `thisComp.layer(index).opacity`.
fn strip_cross_layer_refs(expr: &str, self_ind: i64, self_name: Option<&str>) -> String {
    let bytes = expr.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut pos = 0usize;
    while pos < bytes.len() {
        if let Some(rel) = expr[pos..].find("layer") {
            let start = pos + rel;
            let before_ok = start == 0
                || !(bytes[start - 1].is_ascii_alphanumeric()
                    || bytes[start - 1] == b'_'
                    || bytes[start - 1] == b'$');
            let mut cursor = start + "layer".len();
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if before_ok && bytes.get(cursor) == Some(&b'(') {
                let arg_open = cursor;
                let mut depth = 0usize;
                let mut quote: Option<u8> = None;
                while cursor < bytes.len() {
                    let b = bytes[cursor];
                    if let Some(q) = quote {
                        if b == b'\\' && cursor + 1 < bytes.len() {
                            cursor += 2;
                            continue;
                        }
                        if b == q {
                            quote = None;
                        }
                    } else {
                        match b {
                            b'\'' | b'"' => quote = Some(b),
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    cursor += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    cursor += 1;
                }
                if depth != 0 || cursor <= arg_open + 1 {
                    out.push_str(&expr[pos..]);
                    break;
                }
                let arg_inner = expr[arg_open + 1..cursor - 1].trim();
                let is_known_other_layer = arg_inner
                    .parse::<i64>()
                    .ok()
                    .is_some_and(|n| n != self_ind)
                    || parse_js_quoted_string_with_rest(arg_inner).is_some_and(|(s, rest)| {
                        rest.trim().is_empty() && self_name != Some(s.as_str())
                    });
                if !is_known_other_layer {
                    out.push_str(&expr[pos..cursor]);
                    pos = cursor;
                    continue;
                }
                out.push_str(&expr[pos..start]);
                // Preserve the inner argument expression (e.g. `rotation.value` in
                // `thisComp.layer(rotation.value).position.value`) so intra-layer dependencies
                // referenced inside the layer selector are retained.
                out.push(' ');
                out.push_str(arg_inner);
                out.push(' ');
                // Consume chained `.ident` property accesses belonging to the target layer.
                loop {
                    let save = cursor;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if bytes.get(cursor) != Some(&b'.') {
                        cursor = save;
                        break;
                    }
                    cursor += 1;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    let id_start = cursor;
                    while cursor < bytes.len()
                        && (bytes[cursor].is_ascii_alphanumeric()
                            || bytes[cursor] == b'_'
                            || bytes[cursor] == b'$')
                    {
                        cursor += 1;
                    }
                    if cursor == id_start {
                        cursor = save;
                        break;
                    }
                }
                out.push(' ');
                pos = cursor;
                continue;
            }
            out.push_str(&expr[pos..start + "layer".len()]);
            pos = start + "layer".len();
        } else {
            out.push_str(&expr[pos..]);
            break;
        }
    }
    out
}

fn parse_js_quoted_string_with_rest(raw: &str) -> Option<(String, &str)> {
    let mut chars = raw.chars();
    let quote = chars.next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == quote {
            return Some((out, chars.as_str()));
        }
        if c == '\\' {
            let esc = chars.next()?;
            match esc {
                '\'' => out.push('\''),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                'x' => {
                    let h: String = chars.by_ref().take(2).collect();
                    if let Ok(code) = u8::from_str_radix(&h, 16) {
                        out.push(code as char);
                    }
                }
                'u' => {
                    let h: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&h, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn extract_referenced_effects(expr: &str, efs: &[Value]) -> (Vec<usize>, bool) {
    let mut out = Vec::new();
    let mut has_dynamic = false;
    let bytes = expr.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = expr[pos..].find("effect") {
        let start = pos + rel;
        let before_ok = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'$');
        let mut cursor = start + "effect".len();
        pos = cursor;
        if !before_ok {
            continue;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if matches!(bytes.get(cursor), Some(b'\'' | b'"')) {
            let q = bytes[cursor];
            let mut after_q = cursor + 1;
            while after_q < bytes.len() && bytes[after_q].is_ascii_whitespace() {
                after_q += 1;
            }
            if bytes.get(after_q) == Some(&b']')
                && start > 0
                && bytes[start - 1] == q
            {
                has_dynamic = true;
            }
            continue;
        }
        if bytes.get(cursor) != Some(&b'(') {
            let after_ident_ok = cursor >= bytes.len()
                || !(bytes[cursor].is_ascii_alphanumeric()
                    || bytes[cursor] == b'_'
                    || bytes[cursor] == b'$');
            if after_ident_ok && expr[..start].trim_end().ends_with('.') {
                has_dynamic = true;
            }
            continue;
        }
        cursor += 1;
        let trimmed = expr[cursor..].trim_start();
        if let Some((name, rest)) = parse_js_quoted_string_with_rest(trimmed) {
            if rest.trim_start().starts_with(')') {
                if let Some(idx) = efs.iter().position(|e| {
                    e.get("nm").and_then(Value::as_str) == Some(name.as_str())
                        || e.get("mn").and_then(Value::as_str) == Some(name.as_str())
                }) {
                    out.push(idx);
                }
            } else {
                has_dynamic = true;
            }
        } else {
            let num_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
            let rest = trimmed[num_len..].trim_start();
            if num_len > 0 && rest.starts_with(')') {
                if let Ok(one_based) = trimmed[..num_len].parse::<usize>()
                    && one_based >= 1
                    && one_based <= efs.len()
                {
                    out.push(one_based - 1);
                }
            } else {
                has_dynamic = true;
            }
        }
    }
    (out, has_dynamic)
}

fn topo_order_layers(layers: &[Value]) -> (Vec<usize>, Vec<bool>) {
    let n = layers.len();
    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg: Vec<usize> = vec![0; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut dynamic_layers: Vec<bool> = vec![false; n];

    let find_layer_by_ind = |ind: i64| {
        layers.iter().enumerate().position(|(pos_i, l)| {
            l.get("ind")
                .and_then(Value::as_i64)
                .unwrap_or((pos_i + 1) as i64)
                == ind
        })
    };

    for (i, layer) in layers.iter().enumerate() {
        let mut exprs = Vec::new();
        collect_expr_strings(layer, &mut exprs);
        if exprs.is_empty() {
            continue;
        }
        if let Some(pind) = layer.get("parent").and_then(Value::as_i64)
            && let Some(target) = find_layer_by_ind(pind)
            && target != i
            && !deps[i].contains(&target)
        {
            deps[i].push(target);
            dependents[target].push(i);
            indeg[i] += 1;
        }
        if let Some(efs) = layer.get("ef").and_then(Value::as_array) {
            for ef in efs {
                if let Some(sub) = ef.get("ef").and_then(Value::as_array) {
                    for p in sub {
                        let is_layer_ref = p.get("ty").and_then(Value::as_i64) == Some(10)
                            || p.get("mn").and_then(Value::as_str)
                                == Some("ADBE Layer Control-0001");
                        if is_layer_ref
                            && let Some(lid) = p
                                .get("v")
                                .and_then(|v| v.get("k"))
                                .and_then(Value::as_i64)
                            && let Some(target) = find_layer_by_ind(lid)
                            && target != i
                            && !deps[i].contains(&target)
                        {
                            deps[i].push(target);
                            dependents[target].push(i);
                            indeg[i] += 1;
                        }
                    }
                }
            }
        }
        for expr in exprs {
            let clean_expr = strip_js_comments(&expr);
            let (targets, has_dynamic) = extract_referenced_layers(&clean_expr, layers, i);
            if has_dynamic {
                dynamic_layers[i] = true;
            }
            for target in targets {
                if target != i && !deps[i].contains(&target) {
                    deps[i].push(target);
                    dependents[target].push(i);
                    indeg[i] += 1;
                }
            }
        }
    }

    let priority = |i: usize| -> (bool, usize) {
        let is_ctrl = layers[i].get("ty").and_then(Value::as_i64) == Some(3);
        (!is_ctrl, i)
    };

    let mut ready: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while !ready.is_empty() {
        ready.sort_by_key(|&i| priority(i));
        let u = ready.remove(0);
        if placed[u] {
            continue;
        }
        placed[u] = true;
        order.push(u);
        for &v in &dependents[u] {
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 && !placed[v] {
                ready.push(v);
            }
        }
    }
    // Append any remaining cyclic nodes in deterministic priority order, and schedule them
    // (plus their transitive dependents) for bounded fixpoint re-evaluation so acyclic
    // cross-layer property chains (`A.p -> B.r -> A.o`) converge cleanly.
    let mut rest: Vec<usize> = (0..n).filter(|&i| !placed[i]).collect();
    rest.sort_by_key(|&i| priority(i));
    for &i in &rest {
        dynamic_layers[i] = true;
    }
    order.extend(rest);
    if dynamic_layers.iter().any(|&b| b) {
        let mut queue: Vec<usize> = (0..n).filter(|&i| dynamic_layers[i]).collect();
        while let Some(u) = queue.pop() {
            for &v in &dependents[u] {
                if !dynamic_layers[v] {
                    dynamic_layers[v] = true;
                    queue.push(v);
                }
            }
        }
    } else {
        dynamic_layers.clear();
    }
    (order, dynamic_layers)
}

fn collect_expr_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            if let Some(s) = map.get("x").and_then(Value::as_str)
                && map.contains_key("k")
                && !s.trim().is_empty()
            {
                out.push(s.to_owned());
            }
            for child in map.values() {
                collect_expr_strings(child, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_expr_strings(item, out);
            }
        }
        _ => {}
    }
}

fn parse_relative_layer_index(arg: &str, self_ind: i64) -> Option<i64> {
    let s = arg.trim();
    let rest = if let Some(r) = s.strip_prefix("thisLayer") {
        let r = r.trim_start().strip_prefix('.')?.trim_start();
        r.strip_prefix("index")?
    } else {
        s.strip_prefix("index")?
    };
    if rest
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
    {
        return None;
    }
    let rest = rest.trim_start();
    if rest.starts_with(')') {
        return Some(self_ind);
    }
    let (sign, after_op) = if let Some(r) = rest.strip_prefix('+') {
        (1i64, r.trim_start())
    } else {
        let r = rest.strip_prefix('-')?;
        (-1i64, r.trim_start())
    };
    let num_len = after_op.bytes().take_while(|b| b.is_ascii_digit()).count();
    if num_len == 0 {
        return None;
    }
    let after_num = after_op[num_len..].trim_start();
    if !after_num.starts_with(')') {
        return None;
    }
    let delta: i64 = after_op[..num_len].parse().ok()?;
    self_ind.checked_add(sign.checked_mul(delta)?)
}

fn extract_referenced_layers(expr: &str, layers: &[Value], self_idx: usize) -> (Vec<usize>, bool) {
    let mut out = Vec::new();
    let mut has_dynamic = false;
    let self_ind = layers[self_idx]
        .get("ind")
        .and_then(Value::as_i64)
        .unwrap_or((self_idx + 1) as i64);
    let find_by_ind = |ind: i64| {
        layers.iter().enumerate().position(|(pos_i, l)| {
            l.get("ind")
                .and_then(Value::as_i64)
                .unwrap_or((pos_i + 1) as i64)
                == ind
        })
    };
    let bytes = expr.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = expr[pos..].find("layer") {
        let start = pos + rel;
        let before_ok = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'$');
        let mut cursor = start + "layer".len();
        pos = cursor;
        if !before_ok {
            continue;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if matches!(bytes.get(cursor), Some(b'\'' | b'"')) {
            let q = bytes[cursor];
            let mut after_q = cursor + 1;
            while after_q < bytes.len() && bytes[after_q].is_ascii_whitespace() {
                after_q += 1;
            }
            if bytes.get(after_q) == Some(&b']')
                && start > 0
                && bytes[start - 1] == q
            {
                has_dynamic = true;
            }
            continue;
        }
        if bytes.get(cursor) != Some(&b'(') {
            let after_ident_ok = cursor >= bytes.len()
                || !(bytes[cursor].is_ascii_alphanumeric()
                    || bytes[cursor] == b'_'
                    || bytes[cursor] == b'$');
            if after_ident_ok && expr[..start].trim_end().ends_with('.') {
                has_dynamic = true;
            }
            continue;
        }
        cursor += 1;
        let trimmed = expr[cursor..].trim_start();
        if let Some((name, rest)) = parse_js_quoted_string_with_rest(trimmed) {
            if rest.trim_start().starts_with(')') {
                if let Some(idx) = layers
                    .iter()
                    .position(|l| l.get("nm").and_then(Value::as_str) == Some(name.as_str()))
                {
                    out.push(idx);
                }
            } else {
                has_dynamic = true;
            }
        } else if let Some(ind) = parse_relative_layer_index(trimmed, self_ind) {
            if let Some(idx) = find_by_ind(ind) {
                out.push(idx);
            }
        } else {
            let num_len = trimmed
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'-')
                .count();
            if num_len > 0
                && trimmed[num_len..].trim_start().starts_with(')')
                && let Ok(ind) = trimmed[..num_len].parse::<i64>()
            {
                if let Some(idx) = find_by_ind(ind) {
                    out.push(idx);
                }
            } else {
                has_dynamic = true;
            }
        }
    }
    (out, has_dynamic)
}

fn serialize_shape_item_def(item: &Value, fr: f64, depth: u8) -> Value {
    if depth > 16 {
        return json!({ "nm": "", "mn": "", "items": [], "props": [] });
    }
    let nm = item.get("nm").and_then(Value::as_str).unwrap_or("");
    let mn = item.get("mn").and_then(Value::as_str).unwrap_or("");
    let ix = item.get("ix").and_then(Value::as_i64).unwrap_or(0);
    let ty = item.get("ty").and_then(Value::as_str).unwrap_or("");
    let mut sub_items = Vec::new();
    let mut props = Vec::new();
    let mut tr_val: Option<Value> = None;

    let mut push_prop = |key: &str, alias: &str, def_nm: &str, def_mn: &str, fallback: Value| {
        if let Some(p) = item.get(key)
            && p.is_object()
        {
            let pix = p.get("ix").and_then(Value::as_i64).unwrap_or(0);
            let pdef = serialize_prop_def(Some(p), fr, fallback);
            props.push(json!({
                "nm": def_nm,
                "mn": def_mn,
                "ix": pix,
                "alias": alias,
                "def": pdef,
            }));
        }
    };

    match ty {
        "gr" => {
            if let Some(arr) = item.get("it").and_then(Value::as_array) {
                for child in arr {
                    if child.get("ty").and_then(Value::as_str) == Some("tr") {
                        tr_val = Some(serialize_shape_item_def(child, fr, depth + 1));
                    } else {
                        sub_items.push(serialize_shape_item_def(child, fr, depth + 1));
                    }
                }
            }
        }
        "sh" => {
            push_prop("ks", "path", "Path", "ADBE Vector Shape", json!({ "v": [], "i": [], "o": [], "c": false }));
        }
        "tm" => {
            push_prop("s", "start", "Start", "ADBE Vector Trim Start", json!(0.0));
            push_prop("e", "end", "End", "ADBE Vector Trim End", json!(100.0));
            push_prop("o", "offset", "Offset", "ADBE Vector Trim Offset", json!(0.0));
        }
        "rc" => {
            push_prop("s", "size", "Size", "ADBE Vector Rect Size", json!([0.0, 0.0]));
            push_prop("p", "position", "Position", "ADBE Vector Rect Position", json!([0.0, 0.0]));
            push_prop("r", "roundness", "Roundness", "ADBE Vector Rect Roundness", json!(0.0));
        }
        "el" => {
            push_prop("s", "size", "Size", "ADBE Vector Ellipse Size", json!([0.0, 0.0]));
            push_prop("p", "position", "Position", "ADBE Vector Ellipse Position", json!([0.0, 0.0]));
        }
        "sr" => {
            push_prop("pt", "points", "Points", "ADBE Vector Star Points", json!(5.0));
            push_prop("p", "position", "Position", "ADBE Vector Star Position", json!([0.0, 0.0]));
            push_prop("r", "rotation", "Rotation", "ADBE Vector Star Rotation", json!(0.0));
            push_prop("ir", "innerRadius", "Inner Radius", "ADBE Vector Star Inner Radius", json!(0.0));
            push_prop("or", "outerRadius", "Outer Radius", "ADBE Vector Star Outer Radius", json!(0.0));
        }
        "fl" | "st" => {
            push_prop("c", "color", "Color", "ADBE Vector Fill Color", json!([0.0, 0.0, 0.0, 1.0]));
            push_prop("o", "opacity", "Opacity", "ADBE Vector Fill Opacity", json!(100.0));
            push_prop("w", "strokeWidth", "Stroke Width", "ADBE Vector Stroke Width", json!(1.0));
        }
        "tr" => {
            push_prop("a", "anchorPoint", "Anchor Point", "ADBE Vector Anchor", json!([0.0, 0.0]));
            push_prop("p", "position", "Position", "ADBE Vector Position", json!([0.0, 0.0]));
            push_prop("s", "scale", "Scale", "ADBE Vector Scale", json!([100.0, 100.0]));
            push_prop("r", "rotation", "Rotation", "ADBE Vector Rotation", json!(0.0));
            push_prop("o", "opacity", "Opacity", "ADBE Vector Group Opacity", json!(100.0));
            push_prop("sk", "skew", "Skew", "ADBE Vector Skew", json!(0.0));
            push_prop("sa", "skewAxis", "Skew Axis", "ADBE Vector Skew Axis", json!(0.0));
        }
        _ => {}
    }

    let mut obj = json!({
        "nm": nm,
        "mn": mn,
        "ix": ix,
        "items": sub_items,
        "props": props,
    });
    if let Some(tr) = tr_val
        && let Some(m) = obj.as_object_mut()
    {
        m.insert("tr".to_owned(), tr);
    }
    obj
}

fn serialize_single_effect_group_js(ef: &Value, fr: f64) -> String {
    let ef_nm = ef.get("nm").and_then(Value::as_str).unwrap_or("");
    let ef_mn = ef.get("mn").and_then(Value::as_str).unwrap_or("");
    let mut props = Vec::new();
    if let Some(sub) = ef.get("ef").and_then(Value::as_array) {
        for (pi, p) in sub.iter().enumerate() {
            let p_nm = p.get("nm").and_then(Value::as_str).unwrap_or("");
            let p_mn = p.get("mn").and_then(Value::as_str).unwrap_or("");
            let p_ix = p.get("ix").and_then(Value::as_i64).unwrap_or((pi + 1) as i64);
            let p_def = serialize_prop_def(p.get("v"), fr, json!(0.0));
            props.push(json!({ "nm": p_nm, "mn": p_mn, "ix": p_ix, "def": p_def }));
        }
    }
    let grp = json!({ "nm": ef_nm, "mn": ef_mn, "items": [], "props": props });
    serde_json::to_string(&grp).unwrap_or_else(|_| "{}".to_owned())
}

fn expr_needs_shapes(expr: &str) -> bool {
    expr.contains("content")
        || expr.contains("Contents")
        || expr.contains("ADBE Root Vectors")
        || expr.contains("ADBE Vector")
        || expr.contains("propertyGroup")
}

fn expr_needs_masks(expr: &str) -> bool {
    expr.contains("mask") || expr.contains("Mask") || expr.contains("ADBE Mask")
}

fn serialize_comp_layers_json(
    layers: &[Value],
    orig_layers: &[Value],
    comp: &CompEnv,
    include_shapes: bool,
    include_masks: bool,
) -> String {
    let mut layer_defs = Vec::with_capacity(layers.len());
    for (idx, layer) in layers.iter().enumerate() {
        let orig_layer = orig_layers.get(idx);
        let ind = layer
            .get("ind")
            .and_then(Value::as_i64)
            .unwrap_or((idx + 1) as i64);
        let parent_ind = layer.get("parent").and_then(Value::as_i64);
        let name = layer.get("nm").and_then(Value::as_str).unwrap_or("");
        let lip = f64_field(layer.get("ip")).unwrap_or(comp.ip) / comp.fr;
        let lop = f64_field(layer.get("op")).unwrap_or(comp.op) / comp.fr;
        let st = f64_field(layer.get("st")).unwrap_or(0.0) / comp.fr;
        let lw = f64_field(layer.get("w"))
            .or_else(|| f64_field(layer.get("sw")))
            .unwrap_or(comp.w);
        let lh = f64_field(layer.get("h"))
            .or_else(|| f64_field(layer.get("sh")))
            .unwrap_or(comp.h);

        let ks = layer.get("ks");
        let orig_ks = orig_layer.and_then(|l| l.get("ks"));
        let p_def = serialize_pos_prop_def(
            ks.and_then(|k| k.get("p")),
            orig_ks.and_then(|k| k.get("p")),
            comp.fr,
        );
        let a_def = serialize_prop_def_with_orig(
            ks.and_then(|k| k.get("a")),
            orig_ks.and_then(|k| k.get("a")),
            comp.fr,
            json!([0.0, 0.0]),
        );
        let s_def = serialize_prop_def_with_orig(
            ks.and_then(|k| k.get("s")),
            orig_ks.and_then(|k| k.get("s")),
            comp.fr,
            json!([100.0, 100.0]),
        );
        let r_def = serialize_prop_def_with_orig(
            ks.and_then(|k| k.get("r")),
            orig_ks.and_then(|k| k.get("r")),
            comp.fr,
            json!(0.0),
        );
        let o_def = serialize_prop_def_with_orig(
            ks.and_then(|k| k.get("o")),
            orig_ks.and_then(|k| k.get("o")),
            comp.fr,
            json!(100.0),
        );

        let mut effects = Vec::new();
        let orig_efs = orig_layer.and_then(|l| l.get("ef")).and_then(Value::as_array);
        if let Some(efs) = layer.get("ef").and_then(Value::as_array) {
            for (ei, ef) in efs.iter().enumerate() {
                let ef_nm = ef.get("nm").and_then(Value::as_str).unwrap_or("");
                let ef_mn = ef.get("mn").and_then(Value::as_str).unwrap_or("");
                let orig_sub = orig_efs
                    .and_then(|a| a.get(ei))
                    .and_then(|e| e.get("ef"))
                    .and_then(Value::as_array);
                let mut params = Vec::new();
                if let Some(sub) = ef.get("ef").and_then(Value::as_array) {
                    for (pi, p) in sub.iter().enumerate() {
                        let p_nm = p.get("nm").and_then(Value::as_str).unwrap_or("");
                        let p_mn = p.get("mn").and_then(Value::as_str).unwrap_or("");
                        let p_ix = p.get("ix").and_then(Value::as_i64).unwrap_or((pi + 1) as i64);
                        let orig_p = orig_sub.and_then(|a| a.get(pi)).and_then(|op| op.get("v"));
                        let is_layer_ref = p.get("ty").and_then(Value::as_i64) == Some(10)
                            || p_mn == "ADBE Layer Control-0001";
                        let p_def_v =
                            serialize_prop_def_with_orig(p.get("v"), orig_p, comp.fr, json!(0.0));
                        params.push(json!({
                            "nm": p_nm,
                            "mn": p_mn,
                            "ix": p_ix,
                            "layerRef": is_layer_ref,
                            "def": p_def_v,
                        }));
                    }
                }
                effects.push(json!({ "nm": ef_nm, "mn": ef_mn, "params": params }));
            }
        }

        let shapes_val = if include_shapes {
            let mut shape_items = Vec::new();
            if let Some(shapes) = layer.get("shapes").and_then(Value::as_array) {
                for sh in shapes {
                    shape_items.push(serialize_shape_item_def(sh, comp.fr, 0));
                }
            }
            json!({ "nm": "Contents", "mn": "ADBE Root Vectors Group", "items": shape_items, "props": [] })
        } else {
            Value::Null
        };

        let masks_val = if include_masks {
            let mut masks = Vec::new();
            if let Some(marr) = layer.get("masksProperties").and_then(Value::as_array) {
                for (mi, m) in marr.iter().enumerate() {
                    let m_nm = m.get("nm").and_then(Value::as_str).unwrap_or("");
                    let pt_def = serialize_prop_def(
                        m.get("pt"),
                        comp.fr,
                        json!({ "v": [], "i": [], "o": [], "c": true }),
                    );
                    let op_def = serialize_prop_def(m.get("o"), comp.fr, json!(100.0));
                    masks.push(json!({
                        "nm": m_nm,
                        "mn": "ADBE Mask Atom",
                        "ix": (mi + 1) as i64,
                        "items": [],
                        "props": [
                            { "nm": "Mask Path", "mn": "ADBE Mask Shape", "ix": 1, "alias": "maskPath", "def": pt_def },
                            { "nm": "Mask Opacity", "mn": "ADBE Mask Opacity", "ix": 3, "alias": "maskOpacity", "def": op_def },
                        ]
                    }));
                }
            }
            json!({ "nm": "Masks", "mn": "ADBE Mask Parade", "items": masks, "props": [] })
        } else {
            Value::Null
        };

        layer_defs.push(json!({
            "index": ind,
            "parent": parent_ind,
            "name": name,
            "inPoint": lip,
            "outPoint": lop,
            "startTime": st,
            "width": lw,
            "height": lh,
            "tr": {
                "position": p_def,
                "anchorPoint": a_def,
                "scale": s_def,
                "rotation": r_def,
                "opacity": o_def,
            },
            "effects": effects,
            "shapes": shapes_val,
            "masks": masks_val,
        }));
    }
    serde_json::to_string(&layer_defs).unwrap_or_else(|_| "[]".to_owned())
}

struct CompSetup<'a> {
    base_js: Option<String>,
    shapes_js: Option<String>,
    masks_js: Option<String>,
    both_js: Option<String>,
    external_comps_js: &'a str,
}

impl CompSetup<'_> {
    fn comp_js_for(&self, expr: &str) -> &str {
        match (expr_needs_shapes(expr), expr_needs_masks(expr)) {
            (false, false) => self.base_js.as_deref().unwrap_or(""),
            (true, false) => self.shapes_js.as_deref().unwrap_or(""),
            (false, true) => self.masks_js.as_deref().unwrap_or(""),
            (true, true) => self.both_js.as_deref().unwrap_or(""),
        }
    }
}

fn build_external_comps_js(
    snapshots: &[(Vec<String>, CompEnv, Vec<Value>)],
    include_shapes: bool,
    include_masks: bool,
) -> String {
    let mut out = String::from("__va_comps = {};\n");
    for (keys, cenv, layers) in snapshots {
        if keys.is_empty() {
            continue;
        }
        let layers_json =
            serialize_comp_layers_json(layers, layers, cenv, include_shapes, include_masks);
        let dur = ((cenv.op - cenv.ip) / cenv.fr).max(0.0);
        let fd = 1.0 / cenv.fr;
        out.push_str(&format!(
            "(function(){{ var c = __va_buildComp({layers_json}, {}, {}, {dur}, {fd}); ",
            cenv.w, cenv.h
        ));
        for k in keys {
            let k_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_owned());
            out.push_str(&format!("__va_comps[{k_json}] = c; "));
        }
        out.push_str("})();\n");
    }
    out
}

fn build_single_comp_js(
    layers: &[Value],
    orig_layers: &[Value],
    comp: &CompEnv,
    include_shapes: bool,
    include_masks: bool,
) -> String {
    let layers_json =
        serialize_comp_layers_json(layers, orig_layers, comp, include_shapes, include_masks);
    let dur = ((comp.op - comp.ip) / comp.fr).max(0.0);
    let fd = 1.0 / comp.fr;
    format!(
        "thisComp = __va_buildComp({layers_json}, {w}, {h}, {dur}, {fd});\nvar __va_layers = thisComp.__va_layers;\n",
        w = comp.w,
        h = comp.h,
    )
}

fn build_comp_setup<'a>(
    layers: &[Value],
    orig_layers: &[Value],
    comp: &CompEnv,
    target_val: &Value,
    external_comps_js: &'a str,
) -> CompSetup<'a> {
    let mut exprs = Vec::new();
    collect_expr_strings(target_val, &mut exprs);
    let mut need_base = false;
    let mut need_shapes = false;
    let mut need_masks = false;
    let mut need_both = false;
    for e in &exprs {
        match (expr_needs_shapes(e), expr_needs_masks(e)) {
            (false, false) => need_base = true,
            (true, false) => need_shapes = true,
            (false, true) => need_masks = true,
            (true, true) => need_both = true,
        }
    }
    CompSetup {
        base_js: need_base.then(|| build_single_comp_js(layers, orig_layers, comp, false, false)),
        shapes_js: need_shapes
            .then(|| build_single_comp_js(layers, orig_layers, comp, true, false)),
        masks_js: need_masks
            .then(|| build_single_comp_js(layers, orig_layers, comp, false, true)),
        both_js: need_both.then(|| build_single_comp_js(layers, orig_layers, comp, true, true)),
        external_comps_js,
    }
}

fn walk_and_eval_props(
    val: &mut Value,
    comp: &CompEnv,
    comp_setup: &CompSetup<'_>,
    comp_hold_jumps: &[(f64, f64)],
    layer_pos: usize,
    layer_ind: i64,
) -> Result<(), CompileError> {
    walk_and_eval_props_seeded(
        val,
        comp,
        comp_setup,
        comp_hold_jumps,
        layer_pos,
        layer_ind,
        0x811c_9dc5u32,
        None,
    )
}

fn mix_prop_path_hash(mut h: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[allow(clippy::too_many_arguments)]
fn walk_and_eval_props_seeded(
    val: &mut Value,
    comp: &CompEnv,
    comp_setup: &CompSetup<'_>,
    comp_hold_jumps: &[(f64, f64)],
    layer_pos: usize,
    layer_ind: i64,
    path_hash: u32,
    parent_group_json: Option<&str>,
) -> Result<(), CompileError> {
    match val {
        Value::Object(map) => {
            if let Some(expr) = map
                .get("x")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                && map.contains_key("k")
            {
                bake_expression_property(
                    map,
                    &expr,
                    comp,
                    comp_setup,
                    comp_hold_jumps,
                    layer_pos,
                    layer_ind,
                    path_hash,
                    parent_group_json,
                )?;
                return Ok(());
            }
            // If this object is a shape item (`ty` in shape types) or effect item, serialize it
            // once as the enclosing `propertyGroup(1)` for child expression properties.
            let local_group_json = if map.get("ty").and_then(Value::as_str).is_some_and(|t| {
                matches!(t, "gr" | "sh" | "tm" | "rc" | "el" | "sr" | "fl" | "st" | "tr")
            }) && map.values().any(contains_expression)
            {
                let snap = Value::Object(map.clone());
                let def = serialize_shape_item_def(&snap, comp.fr, 0);
                serde_json::to_string(&def).ok()
            } else {
                None
            };
            let child_parent = local_group_json.as_deref().or(parent_group_json);
            for (k, child) in map.iter_mut() {
                let next_hash = mix_prop_path_hash(path_hash, k.as_bytes());
                walk_and_eval_props_seeded(
                    child,
                    comp,
                    comp_setup,
                    comp_hold_jumps,
                    layer_pos,
                    layer_ind,
                    next_hash,
                    child_parent,
                )?;
            }
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter_mut().enumerate() {
                let next_hash = mix_prop_path_hash(path_hash, &(idx as u32).to_le_bytes());
                walk_and_eval_props_seeded(
                    item,
                    comp,
                    comp_setup,
                    comp_hold_jumps,
                    layer_pos,
                    layer_ind,
                    next_hash,
                    parent_group_json,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn bake_expression_property(
    prop_obj: &mut Map<String, Value>,
    expr: &str,
    comp: &CompEnv,
    comp_setup: &CompSetup<'_>,
    comp_hold_jumps: &[(f64, f64)],
    layer_pos: usize,
    layer_ind: i64,
    prop_hash: u32,
    parent_group_json: Option<&str>,
) -> Result<(), CompileError> {
    // Use an isolated QuickJS runtime/context per property so global bindings cannot leak across
    // unrelated properties, layers, or precomps.
    let (_rt, js_ctx, ticks) = new_expr_runtime()?;
    let prop_val = Value::Object(prop_obj.clone());
    let is_shape_prop = is_bezier_shape_prop(&prop_val);
    let base_is_array = infer_prop_is_array(&prop_val);
    let prop_def = serialize_prop_def(
        Some(&prop_val),
        comp.fr,
        if base_is_array {
            json!([0.0, 0.0])
        } else {
            json!(0.0)
        },
    );
    let prop_def_json = serde_json::to_string(&prop_def).unwrap_or_else(|_| "{}".to_owned());

    // Bind `thisLayer`, `transform`, AE top-level layer transform globals, `index`, `inPoint`,
    // `outPoint`, `startTime`, `thisProperty`, and `numKeys`.
    let parent_bind = if let Some(pg_json) = parent_group_json {
        format!("thisProperty.__va_parent = __va_makeGroup({pg_json}, thisLayer);")
    } else {
        "thisProperty.__va_parent = thisLayer;".to_owned()
    };
    let bind_prop = format!(
        "thisLayer = __va_layers[{layer_pos}]; hasParent = thisLayer.hasParent; parent = thisLayer.parent; \
         transform = thisLayer.transform; \
         anchorPoint = transform.anchorPoint; position = transform.position; scale = transform.scale; \
         rotation = transform.rotation; opacity = transform.opacity; \
         xPosition = transform.xPosition; yPosition = transform.yPosition; \
         index = {layer_ind}; \
         inPoint = thisLayer.inPoint; outPoint = thisLayer.outPoint; startTime = thisLayer.startTime; \
         thisProperty = __va_makeProp({prop_def_json}); {parent_bind} numKeys = thisProperty.numKeys;"
    );

    // Collect sample frames covering `[comp.ip, comp.op]` plus original keyframe times
    // and hold-keyframe jump times across the composition.
    let (mut frames, hold_pre_jumps) = collect_sample_frames(&prop_val, comp, comp_hold_jumps);
    if frames.is_empty() {
        frames.push(comp.ip);
    }

    let prop_seed = (layer_ind as i32).wrapping_mul(0x045d_9f3b) ^ (prop_hash as i32);
    let expr_json = serde_json::to_string(expr).unwrap_or_else(|_| "\"\"".to_owned());
    let clean_expr = strip_js_comments(expr);
    let comp_js = comp_setup.comp_js_for(expr);
    let compiled_src = if contains_js_ident(&clean_expr, "$bm_rt") {
        Some(format!(
            "(function(t) {{ time = t; value = thisProperty.valueAtTime(t); __va_resetFrameRand({prop_seed}); var $bm_rt; {expr}\n; return typeof $bm_rt !== 'undefined' ? $bm_rt : value; }})"
        ))
    } else {
        None
    };

    enum BakedSamples {
        Shapes(Vec<(f64, Value)>),
        Nums(Vec<(f64, Vec<f64>, bool)>),
    }

    let baked = js_ctx.with(|js| -> Result<BakedSamples, CompileError> {
        ticks.store(0, Ordering::Relaxed);
        if !comp_setup.external_comps_js.is_empty() && contains_js_ident(expr, "comp") {
            eval_sloppy::<(), _>(&js, comp_setup.external_comps_js)
                .map_err(|e| format_js_error(&js, "expression external comps setup failed", e))?;
        }
        eval_sloppy::<(), _>(&js, comp_js)
            .map_err(|e| format_js_error(&js, "expression comp setup failed", e))?;
        eval_sloppy::<(), _>(&js, bind_prop.as_str())
            .map_err(|e| format_js_error(&js, "expression property bind failed", e))?;
        eval_sloppy::<(), _>(&js, format!("var __va_expr_src = {expr_json};"))
            .map_err(|e| format_js_error(&js, "expression source bind failed", e))?;

        let direct_step_fn: Option<Function<'_>> = compiled_src
            .as_deref()
            .and_then(|src| eval_sloppy::<JsValue<'_>, _>(&js, src).ok())
            .and_then(|v| v.into_function());
        let eval_source =
            "(function(){ var $bm_rt; var __va_res = eval(__va_expr_src); return typeof $bm_rt !== 'undefined' ? $bm_rt : __va_res; })()";

        let eval_frame = |t_sec: f64| -> Result<JsValue<'_>, CompileError> {
            ticks.store(0, Ordering::Relaxed);
            if let Some(ref f) = direct_step_fn {
                return f
                    .call::<(f64,), JsValue<'_>>((t_sec,))
                    .map_err(|e| format_js_error(&js, "Lottie expression evaluation error", e));
            }
            let step_setup = format!(
                "time = {t_sec}; value = thisProperty.valueAtTime(time); __va_resetFrameRand({prop_seed});"
            );
            eval_sloppy::<(), _>(&js, step_setup)
                .map_err(|e| format_js_error(&js, "expression step setup failed", e))?;
            let result = eval_sloppy::<JsValue<'_>, _>(&js, eval_source)
                .map_err(|e| format_js_error(&js, "Lottie expression evaluation error", e))?;
            if result.is_undefined() {
                eval_sloppy::<JsValue<'_>, _>(&js, "value")
                    .map_err(|e| format_js_error(&js, "Lottie expression value fallback error", e))
            } else {
                Ok(result)
            }
        };

        if is_shape_prop {
            let mut shape_samples: Vec<(f64, Value)> = Vec::with_capacity(frames.len());
            for &f in &frames {
                let t_sec = f / comp.fr;
                let resolved = eval_frame(t_sec)?;
                let shape_json = js_value_to_bezier_shape(&js, &resolved)?;
                shape_samples.push((f, shape_json));
            }
            Ok(BakedSamples::Shapes(shape_samples))
        } else {
            let mut samples: Vec<(f64, Vec<f64>, bool)> = Vec::with_capacity(frames.len());
            for &f in &frames {
                let t_sec = f / comp.fr;
                let resolved = eval_frame(t_sec)?;
                let (nums, is_arr) = js_value_to_nums(&js, &resolved, base_is_array)?;
                samples.push((f, nums, is_arr));
            }
            Ok(BakedSamples::Nums(samples))
        }
    })?;

    let samples = match baked {
        BakedSamples::Shapes(shape_samples) => {
            prop_obj.remove("x");
            let all_equal = shape_samples
                .first()
                .is_none_or(|(_, first)| shape_samples.iter().all(|(_, s)| s == first));
            if all_equal {
                if let Some((_, first)) = shape_samples.into_iter().next() {
                    prop_obj.insert("a".to_owned(), json!(0));
                    prop_obj.insert("k".to_owned(), first);
                }
            } else {
                let topo_differs = |a: &Value, b: &Value| -> bool {
                    let va = a.get("v").and_then(Value::as_array).map(Vec::len);
                    let vb = b.get("v").and_then(Value::as_array).map(Vec::len);
                    let ca = a.get("c").and_then(Value::as_bool);
                    let cb = b.get("c").and_then(Value::as_bool);
                    va != vb || ca != cb
                };
                let mut kfs: Vec<Value> = Vec::with_capacity(shape_samples.len());
                for (idx, (f, shape_val)) in shape_samples.iter().enumerate() {
                    let is_hold_pre = idx + 1 < shape_samples.len()
                        && (hold_pre_jumps.iter().any(|&pt| (pt - *f).abs() <= 1e-5)
                            || topo_differs(shape_val, &shape_samples[idx + 1].1));
                    if idx + 1 < shape_samples.len() {
                        if is_hold_pre {
                            if let Some(prev) = kfs.last_mut().and_then(Value::as_object_mut)
                                && prev.get("s").and_then(Value::as_array).and_then(|a| a.first())
                                    == Some(shape_val)
                            {
                                prev.insert("h".to_owned(), json!(1));
                                continue;
                            }
                            kfs.push(json!({ "t": f, "s": [shape_val], "h": 1 }));
                        } else {
                            kfs.push(json!({
                                "t": f,
                                "s": [shape_val],
                                "e": [&shape_samples[idx + 1].1],
                                "i": { "x": [0.5], "y": [0.5] },
                                "o": { "x": [0.5], "y": [0.5] },
                            }));
                        }
                    } else {
                        kfs.push(json!({ "t": f, "s": [shape_val] }));
                    }
                }
                prop_obj.insert("a".to_owned(), json!(1));
                prop_obj.insert("k".to_owned(), Value::Array(kfs));
            }
            return Ok(());
        }
        BakedSamples::Nums(samples) => samples,
    };

    // Simplify constant or collinear linear runs to keep output keyframes compact.
    let reduced = simplify_samples(&samples);
    prop_obj.remove("x");
    if reduced.len() <= 1 {
        let (nums, is_arr) = reduced
            .first()
            .map(|(_, v, a)| (v.as_slice(), *a))
            .unwrap_or((&[0.0][..], base_is_array));
        prop_obj.insert("a".to_owned(), json!(0));
        prop_obj.insert("k".to_owned(), nums_to_json(nums, is_arr));
    } else {
        let mut kfs: Vec<Value> = Vec::with_capacity(reduced.len());
        let mut idx = 0usize;
        while idx < reduced.len() {
            let (f, ref nums, _) = reduced[idx];
            let is_hold_pre_jump = idx + 1 < reduced.len()
                && hold_pre_jumps.iter().any(|&pt| (pt - f).abs() <= 1e-5);
            if is_hold_pre_jump {
                // Pre-jump sample explicitly inserted before an authored hold transition: mark
                // previous keyframe with `"h": 1` if its value matches, otherwise emit `"h": 1` here.
                if let Some(prev) = kfs.last_mut().and_then(Value::as_object_mut)
                    && prev
                        .get("s")
                        .and_then(Value::as_array)
                        .is_some_and(|pv| {
                            pv.len() == nums.len()
                                && pv.iter().zip(nums.iter()).all(|(a, b)| {
                                    a.as_f64().is_some_and(|av| (av - b).abs() <= 1e-4)
                                })
                        })
                {
                    prev.insert("h".to_owned(), json!(1));
                } else {
                    kfs.push(json!({
                        "t": f,
                        "s": nums,
                        "h": 1,
                    }));
                }
            } else {
                kfs.push(json!({
                    "t": f,
                    "s": nums,
                }));
            }
            idx += 1;
        }
        prop_obj.insert("a".to_owned(), json!(1));
        prop_obj.insert("k".to_owned(), Value::Array(kfs));
    }
    Ok(())
}

fn is_lottie_prop_animated(obj: &Map<String, Value>) -> bool {
    match obj.get("a").and_then(Value::as_i64) {
        Some(1) => true,
        Some(_) => false,
        None => obj
            .get("k")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
            .is_some_and(|e| e.contains_key("t") || e.contains_key("s")),
    }
}

fn collect_value_hold_jumps(
    val: &Value,
    comp: &CompEnv,
    out: &mut Vec<(f64, f64)>,
    depth: u8,
) {
    if depth > 24 || out.len() >= 64 {
        return;
    }
    match val {
        Value::Object(map) => {
            if is_lottie_prop_animated(map)
                && let Some(arr) = map.get("k").and_then(Value::as_array)
            {
                for (i, entry) in arr.iter().enumerate() {
                    if entry.get("h").and_then(Value::as_i64) == Some(1)
                        && let Some(t_cur) = f64_field(entry.get("t"))
                        && let Some(t_next) = arr.get(i + 1).and_then(|n| f64_field(n.get("t")))
                        && t_next > t_cur + 2e-3
                        && t_next >= comp.ip + 2e-3
                        && t_next <= comp.op + 1e-6
                    {
                        let pre = (t_next - 1e-3).clamp(comp.ip, comp.op);
                        if pre > t_cur
                            && pre < t_next
                            && !out.iter().any(|&(p, _)| (p - pre).abs() <= 1e-5)
                        {
                            out.push((pre, t_next.clamp(comp.ip, comp.op)));
                            if out.len() >= 64 {
                                return;
                            }
                        }
                    }
                }
                return;
            }
            for child in map.values() {
                collect_value_hold_jumps(child, comp, out, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_value_hold_jumps(item, comp, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn collect_sample_frames(
    prop: &Value,
    comp: &CompEnv,
    extra_hold_jumps: &[(f64, f64)],
) -> (Vec<f64>, Vec<f64>) {
    let mut frames = Vec::new();
    let mut hold_pre_jumps = Vec::new();
    let span = (comp.op - comp.ip).max(0.0);
    if span <= 1e-6 {
        return (vec![comp.ip], hold_pre_jumps);
    }
    let int_steps = span.ceil() as usize;
    if int_steps <= MAX_EXPR_SAMPLES {
        for s in 0..=int_steps {
            let f = (comp.ip + s as f64).min(comp.op);
            frames.push(f);
        }
    } else {
        for s in 0..=MAX_EXPR_SAMPLES {
            let f = comp.ip + span * (s as f64 / MAX_EXPR_SAMPLES as f64);
            frames.push(f);
        }
    }
    for &(pre, next_f) in extra_hold_jumps {
        frames.push(pre);
        frames.push(next_f);
        hold_pre_jumps.push(pre);
    }
    // Include original authored keyframe times within [ip, op] for exact corner hits,
    // plus a pre-jump sample immediately before each transition out of a hold (`h: 1`) keyframe.
    if prop.as_object().is_some_and(is_lottie_prop_animated)
        && let Some(arr) = prop.get("k").and_then(Value::as_array)
    {
        for (i, entry) in arr.iter().enumerate() {
            if let Some(t) = f64_field(entry.get("t"))
                && t >= comp.ip - 1e-6
                && t <= comp.op + 1e-6
            {
                frames.push(t.clamp(comp.ip, comp.op));
            }
            if entry.get("h").and_then(Value::as_i64) == Some(1)
                && let Some(t_cur) = f64_field(entry.get("t"))
                && let Some(t_next) = arr.get(i + 1).and_then(|n| f64_field(n.get("t")))
                && t_next > t_cur + 2e-3
                && t_next >= comp.ip + 2e-3
                && t_next <= comp.op + 1e-6
            {
                let pre = (t_next - 1e-3).clamp(comp.ip, comp.op);
                if pre > t_cur && pre < t_next {
                    frames.push(pre);
                    hold_pre_jumps.push(pre);
                }
            }
        }
    }
    frames.sort_by(f64::total_cmp);
    frames.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
    (frames, hold_pre_jumps)
}

fn simplify_samples(samples: &[(f64, Vec<f64>, bool)]) -> Vec<(f64, Vec<f64>, bool)> {
    if samples.len() <= 1 {
        return samples.to_vec();
    }
    let first = &samples[0].1;
    let all_const = samples.iter().all(|(_, v, _)| {
        v.len() == first.len()
            && v.iter()
                .zip(first)
                .all(|(a, b)| (a - b).abs() <= 1e-4)
    });
    if all_const {
        return vec![samples[0].clone()];
    }
    // Ramer-Douglas-Peucker simplification bounds the exact max deviation of EVERY omitted
    // sample against the kept linear chord, preventing cumulative drift on slow curves.
    const TOL: f64 = 1e-4;
    let mut keep = vec![false; samples.len()];
    keep[0] = true;
    keep[samples.len() - 1] = true;
    let mut stack = vec![(0usize, samples.len() - 1)];
    while let Some((lo, hi)) = stack.pop() {
        if hi <= lo + 1 {
            continue;
        }
        let a = &samples[lo];
        let b = &samples[hi];
        let span = b.0 - a.0;
        let mut worst_idx = None;
        let mut worst_err = TOL;
        for (idx, cur) in samples.iter().enumerate().take(hi).skip(lo + 1) {
            if cur.2 || a.2 || a.1.len() != cur.1.len() || b.1.len() != cur.1.len() || span <= 1e-9
            {
                worst_idx = Some(idx);
                break;
            }
            let frac = (cur.0 - a.0) / span;
            let err = a
                .1
                .iter()
                .zip(&b.1)
                .zip(&cur.1)
                .map(|((&va, &vb), &vc)| (va + (vb - va) * frac - vc).abs())
                .fold(0.0_f64, f64::max);
            if err > worst_err {
                worst_err = err;
                worst_idx = Some(idx);
            }
        }
        if let Some(split) = worst_idx {
            keep[split] = true;
            stack.push((lo, split));
            stack.push((split, hi));
        }
    }
    samples
        .iter()
        .enumerate()
        .filter(|&(i, _)| keep[i])
        .map(|(_, s)| s.clone())
        .collect()
}

fn js_to_f64<'js>(js: &Ctx<'js>, val: &JsValue<'js>) -> Result<f64, CompileError> {
    if let Some(n) = val.as_number() {
        return Ok(n);
    }
    if let Some(b) = val.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    if val.is_null() {
        return Ok(0.0);
    }
    if val.is_undefined() {
        return Ok(f64::NAN);
    }
    let num_fn: Function<'js> = js
        .globals()
        .get("Number")
        .map_err(|e| format_js_error(js, "expression Number lookup error", e))?;
    let coerced: JsValue<'js> = num_fn
        .call((val.clone(),))
        .map_err(|e| format_js_error(js, "expression numeric coercion error", e))?;
    Ok(coerced.as_number().unwrap_or(f64::NAN))
}

fn js_to_bool<'js>(js: &Ctx<'js>, val: &JsValue<'js>) -> bool {
    if let Some(b) = val.as_bool() {
        return b;
    }
    if let Some(n) = val.as_number() {
        return n != 0.0 && !n.is_nan();
    }
    if val.is_null() || val.is_undefined() {
        return false;
    }
    js.globals()
        .get::<_, Function<'js>>("Boolean")
        .ok()
        .and_then(|f| f.call::<(JsValue<'js>,), bool>((val.clone(),)).ok())
        .unwrap_or(true)
}

fn js_value_to_nums<'js>(
    js: &Ctx<'js>,
    val: &JsValue<'js>,
    default_is_array: bool,
) -> Result<(Vec<f64>, bool), CompileError> {
    js_value_to_nums_depth(js, val, default_is_array, 0)
}

fn js_value_to_nums_depth<'js>(
    js: &Ctx<'js>,
    val: &JsValue<'js>,
    default_is_array: bool,
    depth: u8,
) -> Result<(Vec<f64>, bool), CompileError> {
    if depth >= 16 {
        return Err(CompileError::InvalidLottie(
            "expression result exceeded object .value recursion depth".into(),
        ));
    }
    if let Some(arr) = val.as_array() {
        let len = arr.len().min(16);
        let mut nums = Vec::with_capacity(len);
        for i in 0..len {
            let elem: JsValue<'js> = arr
                .get(i)
                .map_err(|e| format_js_error(js, "expression array element error", e))?;
            let n = js_to_f64(js, &elem).unwrap_or(0.0);
            nums.push(if n.is_finite() { n } else { 0.0 });
        }
        return Ok((nums, true));
    }
    if let Some(obj) = val.as_object()
        && let Ok(inner) = obj.get::<_, JsValue<'js>>("value")
        && !inner.is_undefined()
    {
        return js_value_to_nums_depth(js, &inner, default_is_array, depth + 1);
    }
    let n = js_to_f64(js, val)?;
    let clean = if n.is_finite() { n } else { 0.0 };
    Ok((vec![clean], default_is_array))
}

fn nums_to_json(nums: &[f64], is_arr: bool) -> Value {
    if !is_arr && nums.len() == 1 {
        json!(nums[0])
    } else {
        Value::Array(nums.iter().map(|&v| json!(v)).collect())
    }
}

fn is_bezier_shape_object(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.contains_key("v") && o.contains_key("i") && o.contains_key("o"))
}

fn is_bezier_shape_prop(prop: &Value) -> bool {
    let Some(k) = prop.get("k") else {
        return false;
    };
    if is_bezier_shape_object(k) {
        return true;
    }
    if prop.as_object().is_some_and(is_lottie_prop_animated)
        && let Some(first) = k.as_array().and_then(|a| a.first())
        && let Some(s) = first.get("s")
    {
        return is_bezier_shape_object(s)
            || s.as_array()
                .and_then(|a| a.first())
                .is_some_and(is_bezier_shape_object);
    }
    false
}

fn js_pair_array_to_json<'js>(
    js: &Ctx<'js>,
    val: &JsValue<'js>,
) -> Result<Value, CompileError> {
    let Some(arr) = val.as_array() else {
        return Ok(Value::Array(Vec::new()));
    };
    let len = arr.len().min(4096);
    let mut pairs = Vec::with_capacity(len);
    for i in 0..len {
        let elem: JsValue<'js> = arr
            .get(i)
            .map_err(|e| format_js_error(js, "expression shape array error", e))?;
        let (x, y) = if let Some(parr) = elem.as_array() {
            let x = parr
                .get::<JsValue<'js>>(0)
                .ok()
                .and_then(|v| js_to_f64(js, &v).ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let y = parr
                .get::<JsValue<'js>>(1)
                .ok()
                .and_then(|v| js_to_f64(js, &v).ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            (x, y)
        } else if let Some(pobj) = elem.as_object() {
            let x = pobj
                .get::<_, JsValue<'js>>(0)
                .ok()
                .and_then(|v| js_to_f64(js, &v).ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let y = pobj
                .get::<_, JsValue<'js>>(1)
                .ok()
                .and_then(|v| js_to_f64(js, &v).ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            (x, y)
        } else {
            (0.0, 0.0)
        };
        pairs.push(json!([x, y]));
    }
    Ok(Value::Array(pairs))
}

fn js_value_to_bezier_shape<'js>(
    js: &Ctx<'js>,
    val: &JsValue<'js>,
) -> Result<Value, CompileError> {
    js_value_to_bezier_shape_depth(js, val, 0)
}

fn js_value_to_bezier_shape_depth<'js>(
    js: &Ctx<'js>,
    val: &JsValue<'js>,
    depth: u8,
) -> Result<Value, CompileError> {
    if depth >= 16 {
        return Err(CompileError::InvalidLottie(
            "expression shape result exceeded .value recursion depth".into(),
        ));
    }
    if let Some(obj) = val.as_object() {
        let v_prop = obj.get::<_, JsValue<'js>>("v").ok();
        let i_prop = obj.get::<_, JsValue<'js>>("i").ok();
        let o_prop = obj.get::<_, JsValue<'js>>("o").ok();
        if let (Some(vv), Some(iv), Some(ov)) = (v_prop, i_prop, o_prop)
            && !vv.is_undefined()
            && !iv.is_undefined()
            && !ov.is_undefined()
        {
            let v_json = js_pair_array_to_json(js, &vv)?;
            let i_json = js_pair_array_to_json(js, &iv)?;
            let o_json = js_pair_array_to_json(js, &ov)?;
            let closed = obj
                .get::<_, JsValue<'js>>("c")
                .ok()
                .is_some_and(|cv| js_to_bool(js, &cv));
            return Ok(json!({
                "v": v_json,
                "i": i_json,
                "o": o_json,
                "c": closed,
            }));
        }
        if let Ok(inner) = obj.get::<_, JsValue<'js>>("value")
            && !inner.is_undefined()
        {
            return js_value_to_bezier_shape_depth(js, &inner, depth + 1);
        }
    }
    Err(CompileError::InvalidLottie(
        "path expression did not evaluate to a Bezier shape object".into(),
    ))
}

fn infer_prop_is_array(prop: &Value) -> bool {
    let Some(k) = prop.get("k") else {
        return false;
    };
    if prop.as_object().is_some_and(is_lottie_prop_animated) {
        if let Some(first) = k.as_array().and_then(|a| a.first())
            && let Some(s) = first.get("s")
        {
            return s.as_array().is_some_and(|a| a.len() > 1);
        }
        return false;
    }
    k.as_array().is_some_and(|a| a.len() > 1)
}

fn serialize_pos_prop_def(baked: Option<&Value>, orig: Option<&Value>, fr: f64) -> Value {
    if let Some(obj) = baked.and_then(Value::as_object)
        && obj.get("s").and_then(Value::as_bool) == Some(true)
    {
        let orig_obj = orig.and_then(Value::as_object);
        let x_def = serialize_prop_def_with_orig(
            obj.get("x"),
            orig_obj.and_then(|o| o.get("x")),
            fr,
            json!(0.0),
        );
        let y_def = serialize_prop_def_with_orig(
            obj.get("y"),
            orig_obj.and_then(|o| o.get("y")),
            fr,
            json!(0.0),
        );
        return json!({ "split": true, "x": x_def, "y": y_def });
    }
    serialize_prop_def_with_orig(baked, orig, fr, json!([0.0, 0.0]))
}

fn serialize_prop_def_with_orig(
    baked: Option<&Value>,
    orig: Option<&Value>,
    fr: f64,
    default: Value,
) -> Value {
    let mut def = serialize_prop_def(baked, fr, default.clone());
    if let Some(orig_v) = orig
        && baked != Some(orig_v)
    {
        let orig_def = serialize_prop_def(Some(orig_v), fr, default);
        if let Some(def_map) = def.as_object_mut() {
            if let Some(orig_kfs) = orig_def.get("kfs") {
                def_map.insert("orig_kfs".to_owned(), orig_kfs.clone());
            }
            if let Some(orig_val) = orig_def.get("val") {
                def_map.insert("orig_val".to_owned(), orig_val.clone());
            }
        }
    }
    def
}

fn serialize_prop_def(prop: Option<&Value>, fr: f64, default: Value) -> Value {
    let Some(obj) = prop.and_then(Value::as_object) else {
        return json!({ "val": default, "kfs": [] });
    };
    let Some(k) = obj.get("k") else {
        return json!({ "val": default, "kfs": [] });
    };
    let animated = is_lottie_prop_animated(obj);
    if !animated {
        let v = if let Some(arr) = k.as_array() {
            if default.is_number() && arr.len() == 1 {
                arr[0].clone()
            } else {
                Value::Array(arr.clone())
            }
        } else {
            k.clone()
        };
        return json!({ "val": v, "kfs": [] });
    }
    let Some(arr) = k.as_array() else {
        return json!({ "val": default, "kfs": [] });
    };
    let mut kfs = Vec::with_capacity(arr.len());
    let is_scalar = default.is_number();
    let extract_val = |v: &Value| -> Option<Value> {
        if let Some(a) = v.as_array() {
            if a.len() == 1 && (is_scalar || is_bezier_shape_object(&a[0])) {
                Some(a[0].clone())
            } else {
                Some(Value::Array(a.clone()))
            }
        } else if v.is_number() || is_bezier_shape_object(v) {
            Some(v.clone())
        } else {
            None
        }
    };
    for (idx, entry) in arr.iter().enumerate() {
        let Some(kf_obj) = entry.as_object() else {
            continue;
        };
        let t_sec = f64_field(kf_obj.get("t")).unwrap_or(0.0) / fr;
        let hold = kf_obj.get("h").and_then(Value::as_i64) == Some(1);
        let cb = extract_cubic(kf_obj);
        let sp = extract_spatial(kf_obj);
        if let Some(sv) = kf_obj.get("s").and_then(extract_val) {
            kfs.push(json!({
                "t": t_sec,
                "v": sv,
                "h": hold,
                "cb": cb,
                "sp": sp,
            }));
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = kf_obj.get("e").and_then(extract_val)
            {
                let next_t = f64_field(next_obj.get("t")).unwrap_or(t_sec * fr) / fr;
                kfs.push(json!({
                    "t": next_t,
                    "v": ev,
                    "h": false,
                    "cb": Value::Null,
                }));
                break;
            }
        }
    }
    let init = kfs
        .first()
        .and_then(|k| k.get("v"))
        .cloned()
        .unwrap_or(default);
    json!({ "val": init, "kfs": kfs })
}

fn extract_cubic(kf: &Map<String, Value>) -> Value {
    let field_len = |obj_key: &str, axis_key: &str| -> usize {
        kf.get(obj_key)
            .and_then(|o| o.get(axis_key))
            .and_then(Value::as_array)
            .map_or(1, Vec::len)
    };
    let pick_axis = |obj_key: &str, axis_key: &str, axis: usize| -> Option<f64> {
        let field = kf.get(obj_key)?.get(axis_key)?;
        f64_field(Some(field)).or_else(|| {
            let arr = field.as_array()?;
            arr.get(axis)
                .or_else(|| arr.first())
                .and_then(|v| f64_field(Some(v)))
        })
    };
    let axes = field_len("o", "x")
        .max(field_len("o", "y"))
        .max(field_len("i", "x"))
        .max(field_len("i", "y"))
        .clamp(1, 4);
    let mut segs = Vec::with_capacity(axes);
    for axis in 0..axes {
        let (Some(ox), Some(oy), Some(ix), Some(iy)) = (
            pick_axis("o", "x", axis),
            pick_axis("o", "y", axis),
            pick_axis("i", "x", axis),
            pick_axis("i", "y", axis),
        ) else {
            return Value::Null;
        };
        segs.push(json!([ox.clamp(0.0, 1.0), oy, ix.clamp(0.0, 1.0), iy]));
    }
    Value::Array(segs)
}

fn extract_spatial(kf: &Map<String, Value>) -> Value {
    let parse_v2 = |key: &str| -> [f64; 2] {
        kf.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                [
                    f64_field(a.first()).unwrap_or(0.0),
                    f64_field(a.get(1)).unwrap_or(0.0),
                ]
            })
            .unwrap_or([0.0, 0.0])
    };
    let to = parse_v2("to");
    let ti = parse_v2("ti");
    if to[0].abs() > 1e-5 || to[1].abs() > 1e-5 || ti[0].abs() > 1e-5 || ti[1].abs() > 1e-5 {
        json!([to, ti])
    } else {
        Value::Null
    }
}

fn f64_field(v: Option<&Value>) -> Option<f64> {
    v?.as_f64().filter(|n| n.is_finite())
}
