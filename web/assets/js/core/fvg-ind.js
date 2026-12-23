/* FVG + Smoothed MA 5/52/200 —— 指标计算层（纯函数，无 DOM）
 * 逐行对照 Pine 原脚本移植：SMMA/EMA/WMA/SMA、ATR、居中最小二乘、
 * Kalman 局部线性趋势、阻尼外推 τ、FVG 识别与三档失效判定。
 * 来源：2026-11-28 的 chart-app/js/indicators.js（用户自己的 FVG 指标）
 */

/* ═══════════════════════════════════════════════════════════════════════════
 *  indicators.js — 指标计算层（纯函数，无 DOM 依赖）
 *  逐行对照 Pine 原脚本移植：SMMA/EMA/WMA/SMA、ATR、居中最小二乘、
 *  Kalman 局部线性趋势、阻尼外推 τ、FVG 识别与三档失效判定。
 * ═══════════════════════════════════════════════════════════════════════════ */

const IND = {};

/* ─────────────────────────── 基础平滑 ─────────────────────────── */

IND.sma = function (src, len) {
  const out = new Array(src.length).fill(null);
  let sum = 0;
  for (let i = 0; i < src.length; i++) {
    const v = src[i];
    if (v == null || !isFinite(v)) { sum = 0; continue; }
    sum += v;
    if (i >= len) sum -= src[i - len];
    if (i >= len - 1) out[i] = sum / len;
  }
  return out;
};

// Pine ta.ema：以 SMA(len) 作为种子，其后按 2/(len+1) 递推
IND.ema = function (src, len) {
  const out = new Array(src.length).fill(null);
  const a = 2 / (len + 1);
  let prev = null;
  for (let i = 0; i < src.length; i++) {
    const v = src[i];
    if (v == null || !isFinite(v)) continue;
    if (prev === null) {
      if (i >= len - 1) {
        let s = 0;
        for (let k = i - len + 1; k <= i; k++) s += src[k];
        prev = s / len;
        out[i] = prev;
      }
    } else {
      prev = a * v + (1 - a) * prev;
      out[i] = prev;
    }
  }
  return out;
};

// Pine ta.rma：Wilder 平滑，即 SMMA
IND.rma = function (src, len) {
  const out = new Array(src.length).fill(null);
  let prev = null;
  for (let i = 0; i < src.length; i++) {
    const v = src[i];
    if (v == null || !isFinite(v)) continue;
    if (prev === null) {
      if (i >= len - 1) {
        let s = 0;
        for (let k = i - len + 1; k <= i; k++) s += src[k];
        prev = s / len;
        out[i] = prev;
      }
    } else {
      prev = (prev * (len - 1) + v) / len;
      out[i] = prev;
    }
  }
  return out;
};

IND.wma = function (src, len) {
  const out = new Array(src.length).fill(null);
  const denom = (len * (len + 1)) / 2;
  for (let i = len - 1; i < src.length; i++) {
    let s = 0;
    for (let k = 0; k < len; k++) s += src[i - k] * (len - k);
    out[i] = s / denom;
  }
  return out;
};

IND.smooth = function (src, len, type) {
  if (type === 'ema') return IND.ema(src, len);
  if (type === 'wma') return IND.wma(src, len);
  if (type === 'sma') return IND.sma(src, len);
  return IND.rma(src, len);
};

/* ─────────────────────────── ATR ─────────────────────────── */

IND.atr = function (candles, len) {
  const tr = new Array(candles.length);
  for (let i = 0; i < candles.length; i++) {
    const c = candles[i];
    if (i === 0) { tr[i] = c.high - c.low; continue; }
    const pc = candles[i - 1].close;
    tr[i] = Math.max(c.high - c.low, Math.abs(c.high - pc), Math.abs(c.low - pc));
  }
  return IND.rma(tr, len);
};

/* ─────────────────── 居中最小二乘（线性 / 二次）─────────────────── */
/*  x = ctr - i：x 增大 = 时间向前，故 b 的单位是「每根K线」           */
/*  返回 sseL / sseQ 两套残差，由调用方按模型取用，保证自由度匹配      */
IND.fitStats = function (values, n) {
  const L = values.length;
  if (L < n || n < 3) return null;
  const ctr = (n - 1) / 2;
  let s2 = 0, s4 = 0, sy = 0, sxy = 0, sx2y = 0, sy2 = 0;
  for (let i = 0; i < n; i++) {
    const v = values[L - 1 - i];
    if (v == null || !isFinite(v)) return null;
    const x = ctr - i;
    const x2 = x * x;
    s2 += x2; s4 += x2 * x2; sy += v; sxy += x * v; sx2y += x2 * v; sy2 += v * v;
  }
  const nf = n;
  const syyc = sy2 - (sy * sy) / nf;
  const sx2yc = sx2y - (sy * s2) / nf;
  const den = s4 - (s2 * s2) / nf;
  const b = s2 > 0 ? sxy / s2 : 0;
  const c = den > 0 ? sx2yc / den : 0;
  const sseL = Math.max(syyc - b * sxy, 0);
  const sseQ = Math.max(sseL - c * sx2yc, 0);
  return { b, c, sseL, sseQ, s2, den, ctr };
};

// 二次项显著性 t = |c| / se(c)，se(c) = σ/√den
IND.curvT = function (c, sse, den, n) {
  const se = (n > 3 && den > 0) ? Math.sqrt(Math.max(sse, 0) / (n - 3)) / Math.sqrt(den) : 0;
  return se > 0 ? Math.abs(c) / se : 999;
};

/* ─────────────────── Kalman 局部线性趋势 ─────────────────── */

IND.kStep = function (st, z, qL, qS, r, phi) {
  const lp = st.lvl + phi * st.slp;
  const sp = phi * st.slp;
  const p00p = st.p00 + 2 * phi * st.p01 + phi * phi * st.p11 + qL;
  const p01p = phi * st.p01 + phi * phi * st.p11;
  const p11p = phi * phi * st.p11 + qS;
  const s = p00p + r;
  const k0 = s > 0 ? p00p / s : 0;
  const k1 = s > 0 ? p01p / s : 0;
  const inn = z - lp;
  return {
    lvl: lp + k0 * inn,
    slp: sp + k1 * inn,
    p00: (1 - k0) * p00p,
    p01: (1 - k0) * p01p,
    p11: p11p - k1 * p01p,
  };
};

// 滤波器内部 phi 固定为 1：阻尼只作用于「预测」，不污染「估计」
IND.kalmanRun = function (values, atrW, opt) {
  const n = values.length;
  const slopes = new Array(n).fill(null);
  let st = null;
  for (let i = 0; i < n; i++) {
    const z = values[i], aw = atrW[i];
    if (z == null || !isFinite(z) || aw == null || !isFinite(aw) || aw <= 0) continue;
    const kR = Math.pow(opt.noise * aw, 2);
    if (!(kR > 0)) continue;
    const kQL = kR * 0.09;
    const kQS = kR * opt.slope * opt.slope;
    if (!st) st = { lvl: z, slp: 0, p00: 0.01, p01: 0, p11: 0.001 };
    else st = IND.kStep(st, z, kQL, kQS, kR, 1.0);
    slopes[i] = st.slp;
  }
  return { state: st || { lvl: null, slp: 0, p00: 0, p01: 0, p11: 0 }, slopes };
};

/* ─────────────────── 阻尼：等效步长 τ ─────────────────── */
IND.tauOf = function (h, phi) {
  return phi >= 0.9999 ? h : (phi * (1 - Math.pow(phi, h))) / (1 - phi);
};

/* ─────────────────── 采样点：把 projLen 根切成 seg 段 ─────────────────── */
IND.buildOffs = function (plen, segs) {
  const sg = Math.min(segs, plen);
  const out = [];
  for (let j = 0; j <= sg; j++) out.push(Math.round((j * plen) / sg));
  return out;
};

/* ─────────────────── 预测路径（工作域）─────────────────── */
IND.buildProjection = function (o) {
  const path = [o.base];
  for (let h = 1; h <= o.projLen; h++) {
    const tau = IND.tauOf(h, o.phi);
    const xh = o.xLast + tau;
    let d = o.isKal
      ? o.kSlp * tau
      : o.b * tau + (o.isQuad ? o.c * (xh * xh - o.xLast * o.xLast) : 0);
    if (o.cap > 0) d = Math.max(-o.cap, Math.min(o.cap, d));
    path.push(o.base + d);
  }
  return path;
};

IND.predHalf = function (sig, x, nf, s2, den, quad, kk) {
  let v = 1 + 1 / nf + (x * x) / s2;
  if (quad && den > 0) { const x2 = x * x; v += (x2 * x2) / den; }
  return kk * sig * Math.sqrt(v);
};

/* ─────────────────── 误差带（工作域）─────────────────── */
IND.buildBand = function (ys, xLast, sse, s2, den, kst, offs, sgn, o) {
  const kFit = o.isQuad ? 3 : 2;
  const sig = o.slopeWin > kFit ? Math.sqrt(Math.max(sse, 0) / (o.slopeWin - kFit)) : 0;
  const out = [];
  for (let j = 0; j < offs.length; j++) {
    const off = offs[j];
    let hw;
    if (o.bandMode === 'kalman') {
      const tau = IND.tauOf(off, o.phi);
      const v = kst.p00 + 2 * tau * kst.p01 + tau * tau * kst.p11 + off * o.kQL;
      hw = o.bandK * Math.sqrt(Math.max(v, 0));
    } else if (o.bandMode === 'reg') {
      hw = IND.predHalf(sig, xLast + IND.tauOf(off, o.phi), o.slopeWin, s2, den, o.isQuad, o.bandK);
    } else {
      hw = o.atrW * Math.sqrt(Math.max(off, 1)) * o.bandK;
    }
    out.push(ys[j] + sgn * hw);
  }
  return out;
};

/* ─────────────────── FVG 识别 + 失效判定 ─────────────────── */
IND.detectFVG = function (candles, o) {
  const out = [];
  const atrArr = IND.atr(candles, o.atrLen || 14);

  for (let i = 2; i < candles.length; i++) {
    const c = candles[i], p2 = candles[i - 2];
    const minGap = (o.minAtrMult || 0) * (atrArr[i] || 0);

    if (o.showBull) {
      const size = c.low - p2.high;
      if (size > 0 && size >= minGap) {
        out.push({ start: i - 2, end: i, top: c.low, bot: p2.high, bull: true, deadAt: null });
      }
    }
    if (o.showBear) {
      const size = p2.low - c.high;
      if (size > 0 && size >= minGap) {
        out.push({ start: i - 2, end: i, top: p2.low, bot: c.high, bull: false, deadAt: null });
      }
    }
  }

  // 失效判定：Touch / 50% CE / Full Fill 三档
  for (const f of out) {
    const mid = (f.top + f.bot) / 2;
    for (let j = f.end + 1; j < candles.length; j++) {
      const c = candles[j];
      let hit;
      if (o.mitig === 'touch') hit = f.bull ? c.low <= f.top : c.high >= f.bot;
      else if (o.mitig === 'ce') hit = f.bull ? c.low <= mid : c.high >= mid;
      else hit = f.bull ? c.low <= f.bot : c.high >= f.top;
      if (hit) { f.deadAt = j; break; }
    }
  }
  return out;
};



export { IND };
