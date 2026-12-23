/* FVG + Smoothed MA 5/52/200 —— 计算管线
 * 把 chart-app/js/pane.js 的 compute() 抽出来做成纯函数：
 * 输入 K 线数组（{time, open, high, low, close}，time 为秒）和参数，输出
 * 4 条均线、预测折线/误差带、斜率标签、FVG 盒，交给 Cell 写进图表。
 */

import { IND } from './fvg-ind.js';

/** 默认参数：和 chart-app 的 CFG 一致（对齐用户 Pine 脚本的默认值） */
export const FVG_DEFAULTS = {
  showMA: true, maType: 'smma', len5: 5, len52: 52, len200: 200,
  showEMA200: true, lenEMA200: 200,

  showFVG: true, showBull: true, showBear: true,
  colBull: '#089981', colBear: '#f23645',
  transp: 82, minAtrMult: 0, atrLen: 14, maxBoxes: 20,
  mitig: 'full', keepMitig: false, extendRight: true, extendBars: 0,
  showText: true, fadeAge: true, fadeSpan: 80, fadeMax: 12,

  model: 'kalman', projLen: 30, projSeg: 8, phi: 0.97,
  maxAtr: 6, slopeWin: 20, quadGate: true, quadT: 2.0,
  proj5: false, proj52: true, proj200: true, projEMA: true,
  showSlopeTag: true, projTransp: 25,
  useLog: true, kalNoise: 1.0, kalSlope: 0.05,

  bandMode: 'kalman', bandK: 1.0, bandAtrLen: 14,
};

function rgba(hex, a) {
  const h = String(hex).replace('#', '');
  const v = h.length === 3 ? h.split('').map((c) => c + c).join('') : h;
  const n = parseInt(v, 16);
  if (!isFinite(n)) return hex;
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${a})`;
}

/**
 * @param candles [{time, open, high, low, close}]
 * @param cfg 参数（缺省用 FVG_DEFAULTS 补）
 * @param opts { decimals, colors: {ma5, ma52, ma200, maEma} }
 */
export function computeFvg(candles, cfgIn, opts) {
  const cfg = { ...FVG_DEFAULTS, ...(cfgIn || {}) };
  const o = opts || {};
  const c = candles;
  if (!c || c.length < 10) return null;
  const last = c.length - 1;
  const close = c.map((x) => x.close);
  const useLog = cfg.useLog;

  const toW = (v) => ((v == null || !isFinite(v)) ? null : (useLog ? Math.log(Math.max(v, 1e-10)) : v));
  const toD = (v) => ((v == null || !isFinite(v)) ? null : (useLog ? Math.exp(v) : v));

  const ma5 = IND.smooth(close, cfg.len5, cfg.maType);
  const ma52 = IND.smooth(close, cfg.len52, cfg.maType);
  const ma200 = IND.smooth(close, cfg.len200, cfg.maType);
  const ema200 = IND.ema(close, cfg.lenEMA200);

  const atrBand = IND.atr(c, cfg.bandAtrLen);
  const atrW = atrBand.map((v, i) => (v == null ? null : (useLog ? v / close[i] : v)));

  const model = cfg.model;
  const isKal = model === 'kalman';
  const isQuad = model === 'quad' || model === 'quadDamp';
  const usePhi = model === 'linDamp' || model === 'quadDamp' || isKal;
  const phiEff = usePhi ? cfg.phi : 1;

  const kOpt = { noise: cfg.kalNoise, slope: cfg.kalSlope };
  const kal5 = IND.kalmanRun(ma5.map(toW), atrW, kOpt);
  const kal52 = IND.kalmanRun(ma52.map(toW), atrW, kOpt);
  const kal200 = IND.kalmanRun(ma200.map(toW), atrW, kOpt);
  const kalEMA = IND.kalmanRun(ema200.map(toW), atrW, kOpt);

  const awLast = atrW[last] || 0;
  const kRlast = Math.pow(cfg.kalNoise * awLast, 2);
  const kQLlast = kRlast * 0.09;
  const cap = cfg.maxAtr > 0 ? cfg.maxAtr * awLast : 1e10;
  const offs = IND.buildOffs(cfg.projLen, cfg.projSeg);

  const slopeToDisp = (s) => ((s == null || !isFinite(s)) ? 0 : (useLog ? s * close[last] : s));

  const paths = [];
  const labels = [];
  const C = o.colors || {};

  const buildOne = (maArr, kal, color, showProj) => {
    const v = maArr[last];
    if (v == null || !isFinite(v)) return null;
    const stats = IND.fitStats(maArr.map(toW), cfg.slopeWin);
    if (!stats) return null;

    const sse = isQuad ? stats.sseQ : stats.sseL;
    const t = IND.curvT(stats.c, sse, stats.den, cfg.slopeWin);
    const cE = (isQuad && cfg.quadGate && t < cfg.quadT) ? 0 : stats.c;

    const gS = isKal ? slopeToDisp(kal.state.slp) : slopeToDisp(stats.b + 2 * cE * stats.ctr);
    if (!showProj) return { gS, yEnd: null };

    const pathW = IND.buildProjection({
      base: toW(v), b: stats.b, c: cE, xLast: stats.ctr,
      kSlp: kal.state.slp, projLen: cfg.projLen, phi: phiEff,
      isKal, isQuad, cap,
    });
    const ys = offs.map((x) => toD(pathW[x]));

    paths.push({
      points: offs.map((x, j) => ({ i: last + x, v: ys[j] })),
      color: rgba(color, (100 - cfg.projTransp) / 100),
      width: 2, dash: [5, 4],
    });

    if (cfg.bandMode !== 'off') {
      const bOpt = {
        isQuad, slopeWin: cfg.slopeWin, bandMode: cfg.bandMode,
        phi: phiEff, kQL: kQLlast, bandK: cfg.bandK, atrW: awLast,
      };
      [1, -1].forEach((sgn) => {
        const bandW = IND.buildBand(pathW, stats.ctr, sse, stats.s2, stats.den, kal.state, offs, sgn, bOpt);
        const bandYs = bandW.map(toD);
        paths.push({
          points: offs.map((x, j) => ({ i: last + x, v: bandYs[j] })),
          color: rgba(color, 0.28), width: 1, dash: [2, 3],
        });
      });
    }
    return { gS, yEnd: ys[ys.length - 1] };
  };

  const r5 = buildOne(ma5, kal5, C.ma5 || '#ff9800', cfg.proj5);
  const r52 = buildOne(ma52, kal52, C.ma52 || '#089981', cfg.proj52);
  const r200 = buildOne(ma200, kal200, C.ma200 || '#131722', cfg.proj200);
  const rEMA = buildOne(ema200, kalEMA, C.maEma || '#673ab7', cfg.projEMA);

  const atrLast = atrBand[last] || 0;
  const slopeColor = (s) => (Math.abs(s) * cfg.projLen < 0.5 * atrLast ? '#787B86' : (s > 0 ? '#089981' : '#F23645'));
  const tagSuf = usePhi ? ` · 视界 ${IND.tauOf(cfg.projLen, phiEff).toFixed(1)} 根` : '';
  const dec = o.decimals == null ? 2 : o.decimals;

  if (cfg.showSlopeTag) {
    const push = (r) => {
      if (!r || r.yEnd == null) return;
      labels.push({
        i: last + cfg.projLen, v: r.yEnd,
        text: `斜率 ${r.gS.toFixed(dec)}/根${tagSuf}`,
        color: slopeColor(r.gS),
      });
    };
    push(r52); push(r200); push(rEMA); push(r5);
  }

  const boxes = [];
  if (cfg.showFVG) {
    const fvgs = IND.detectFVG(c, {
      showBull: cfg.showBull, showBear: cfg.showBear,
      minAtrMult: cfg.minAtrMult, atrLen: cfg.atrLen, mitig: cfg.mitig,
    });
    let pool = fvgs.filter((f) => !f.deadAt || cfg.keepMitig);
    if (pool.length > cfg.maxBoxes) pool = pool.slice(pool.length - cfg.maxBoxes);

    for (let k = 0; k < pool.length; k++) {
      const f = pool[k];
      const dead = f.deadAt != null;
      const baseCol = dead ? '#8b949e' : (f.bull ? cfg.colBull : cfg.colBear);
      const age = last - f.start;
      const fade = cfg.fadeAge ? Math.min(cfg.fadeMax, (age / cfg.fadeSpan) * cfg.fadeMax) : 0;
      const fillA = Math.max(0, Math.min(1, (100 - Math.min(100, cfg.transp + fade)) / 100));
      const borderA = Math.max(0, Math.min(1, (100 - Math.min(100, 40 + fade)) / 100));
      const x2 = cfg.extendRight ? last + cfg.extendBars : f.end;
      const pct = f.bot > 0 ? ((f.top - f.bot) / f.bot) * 100 : 0;

      boxes.push({
        x1: f.start, x2, top: f.top, bot: f.bot,
        fill: rgba(baseCol, fillA),
        border: rgba(baseCol, borderA),
        text: (cfg.showText && !dead) ? pct.toFixed(1) + '%' : '',
        textColor: rgba(baseCol, 0.95),
      });
    }
  }

  return { last, ma5, ma52, ma200, ema200, paths, labels, boxes };
}
