/* FVG 绘图层：基于 lightweight-charts v5 的 Series Primitive（canvas）
 * 画 FVG 盒、预测折线/误差带、斜率标签。
 * 来源：2026-11-28 的 chart-app/js/primitives.js
 */
/* ═══════════════════════════════════════════════════════════════════════════
 *  primitives.js — 自定义绘图层
 *  一次性绘制：FVG 盒、预测折线、斜率标签、用户手绘图形（趋势线/水平线/矩形/斐波那契/文字）
 *  基于 lightweight-charts v5 的 Series Primitive，坐标在每次重绘时按当前缩放重算。
 * ═══════════════════════════════════════════════════════════════════════════ */

const FONT = '-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif';
const FIB_LEVELS = [0, 0.236, 0.382, 0.5, 0.618, 0.786, 1];

function fmt(v, d) {
  if (v == null || !isFinite(v)) return '—';
  return v.toFixed(d == null ? 2 : d);
}

function rgba(hex, a) {
  const h = String(hex).replace('#', '');
  const v = h.length === 3 ? h.split('').map(function (c) { return c + c; }).join('') : h;
  const n = parseInt(v, 16);
  if (!isFinite(n)) return hex;
  return 'rgba(' + ((n >> 16) & 255) + ',' + ((n >> 8) & 255) + ',' + (n & 255) + ',' + a + ')';
}

// 线型 → canvas 虚线数组
function dashOf(style) {
  if (style === 'dashed') return [7, 4];
  if (style === 'dotted') return [1.5, 3];
  return null;
}

function roundRect(ctx, x, y, w, h, r) {
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.lineTo(x + w - r, y);
  ctx.quadraticCurveTo(x + w, y, x + w, y + r);
  ctx.lineTo(x + w, y + h - r);
  ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
  ctx.lineTo(x + r, y + h);
  ctx.quadraticCurveTo(x, y + h, x, y + h - r);
  ctx.lineTo(x, y + r);
  ctx.quadraticCurveTo(x, y, x + r, y);
  ctx.closePath();
}

/* ─────────────────────────── 视图：坐标换算 ─────────────────────────── */

class OverlayView {
  constructor(primitive) {
    this._p = primitive;
    this._boxes = [];
    this._paths = [];
    this._labels = [];
    this._ops = [];
  }

  update() {
    this._boxes = [];
    this._paths = [];
    this._labels = [];
    this._ops = [];

    const p = this._p;
    const st = p._state;
    const chart = p._chart;
    const series = p._series;
    if (!chart || !series || !st) return;

    const ts = chart.timeScale();
    const lastIdx = st.lastIndex;
    const xLast = ts.logicalToCoordinate(lastIdx);
    if (xLast == null) return;

    this._ui = st.ui || {};

    const xPrev = ts.logicalToCoordinate(lastIdx - 1);
    const bs = (xPrev != null && Math.abs(xLast - xPrev) > 0.01) ? (xLast - xPrev) : 6;
    const paneW = ts.width();

    const xOf = function (i) { return xLast + (i - lastIdx) * bs; };
    const yOf = function (v) { return series.priceToCoordinate(v); };

    // ── FVG 盒 ──
    for (let k = 0; k < st.boxes.length; k++) {
      const b = st.boxes[k];
      const x1 = xOf(b.x1), x2 = xOf(b.x2);
      const y1 = yOf(b.top), y2 = yOf(b.bot);
      if (x1 == null || x2 == null || y1 == null || y2 == null) continue;
      this._boxes.push({
        x: Math.min(x1, x2), y: Math.min(y1, y2),
        w: Math.abs(x2 - x1), h: Math.abs(y2 - y1),
        fill: b.fill, border: b.border, text: b.text, textColor: b.textColor,
      });
    }

    // ── 预测折线 ──
    for (let k = 0; k < st.paths.length; k++) {
      const pa = st.paths[k];
      const pts = [];
      for (let j = 0; j < pa.points.length; j++) {
        const x = xOf(pa.points[j].i);
        const y = yOf(pa.points[j].v);
        if (x == null || y == null) continue;
        pts.push({ x: x, y: y });
      }
      if (pts.length > 1) {
        this._paths.push({ pts: pts, color: pa.color, width: pa.width, dash: pa.dash || null });
      }
    }

    // ── 斜率标签 ──
    for (let k = 0; k < st.labels.length; k++) {
      const l = st.labels[k];
      const x = xOf(l.i), y = yOf(l.v);
      if (x == null || y == null) continue;
      this._labels.push({ x: x, y: y, text: l.text, color: l.color });
    }
    this._labels.sort(function (a, b) { return a.y - b.y; });
    let prevY = -1e9;
    for (let k = 0; k < this._labels.length; k++) {
      const l = this._labels[k];
      if (l.y - prevY < 17) l.y = prevY + 17;
      prevY = l.y;
    }

    // ── 手绘图形 ──
    const drawings = st.drawings || [];
    if (!drawings.length) return;

    const timeToX = function (t) {
      if (st.timeIndex) {
        const idx = st.timeIndex.get(t);
        if (idx != null) return xOf(idx);
      }
      if (!st.lastTime || !st.barInterval) return null;
      return xOf(st.lastIndex) + ((t - st.lastTime) / st.barInterval) * bs;
    };

    const ops = [];
    const dec = st.decimals == null ? 2 : st.decimals;

    for (let k = 0; k < drawings.length; k++) {
      const d = drawings[k];
      const sel = d.id === st.selectedId;
      const col = d.color || '#58a6ff';
      const lw = d.width || 1.5;

      // 警报高亮用的两种图元：直接按时间戳换算坐标，不需要 points
      if (d.type === 'fvg618') {
        const x1 = timeToX(d.t1), x2 = timeToX(d.t2);
        const y = yOf(d.price);
        if (x1 == null || x2 == null || y == null) continue;
        ops.push({ t: 'seg', a: { x: x1, y: y }, b: { x: x2, y: y }, color: col, width: lw, dash: dashOf(d.style || 'dashed') });
        ops.push({ t: 'tag', x: x1 + 4, y: y, text: d.label || fmt(d.price, dec), color: col, align: 'left' });
        continue;
      }
      if (d.type === 'fvgzone') {
        const x1 = timeToX(d.t1), x2 = timeToX(d.t2);
        const y1 = yOf(d.top), y2 = yOf(d.bot);
        if (x1 == null || x2 == null || y1 == null || y2 == null) continue;
        ops.push({
          t: 'rect', x: Math.min(x1, x2), y: Math.min(y1, y2),
          w: Math.abs(x2 - x1), h: Math.abs(y2 - y1),
          color: col, width: 1, fill: rgba(col, 0.12), dash: dashOf('dashed'),
        });
        continue;
      }
      if (!d.points || !d.points.length) continue;

      const pts = [];
      let ok = true;
      for (let j = 0; j < d.points.length; j++) {
        const x = timeToX(d.points[j].time);
        const y = yOf(d.points[j].price);
        if (x == null || y == null) { ok = false; break; }
        pts.push({ x: x, y: y });
      }
      if (!ok || !pts.length) continue;

      if (d.type === 'trend' || d.type === 'ray') {
        if (pts.length < 2) continue;
        let a = pts[0], b = pts[1];
        if (d.type === 'ray') {
          const dx = b.x - a.x, dy = b.y - a.y;
          if (Math.abs(dx) > 0.01) {
            const kk = (paneW - a.x) / dx;
            if (kk > 0) b = { x: a.x + dx * kk, y: a.y + dy * kk };
          }
        }
        ops.push({ t: 'seg', a: a, b: b, color: col, width: lw, dash: dashOf(d.style) });
      } else if (d.type === 'hline') {
        ops.push({ t: 'seg', a: { x: 0, y: pts[0].y }, b: { x: paneW, y: pts[0].y }, color: col, width: lw, dash: dashOf(d.style) });
        ops.push({ t: 'tag', x: paneW - 2, y: pts[0].y, text: fmt(d.points[0].price, dec), color: col, align: 'right' });
      } else if (d.type === 'rect') {
        if (pts.length < 2) continue;
        const x = Math.min(pts[0].x, pts[1].x), y = Math.min(pts[0].y, pts[1].y);
        ops.push({
          t: 'rect', x: x, y: y,
          w: Math.abs(pts[1].x - pts[0].x), h: Math.abs(pts[1].y - pts[0].y),
          color: col, width: lw, fill: rgba(col, 0.09), dash: dashOf(d.style),
        });
      } else if (d.type === 'fib') {
        if (pts.length < 2) continue;
        const x1 = Math.min(pts[0].x, pts[1].x), x2 = Math.max(pts[0].x, pts[1].x);
        const p1 = d.points[0].price, p2 = d.points[1].price;
        for (let li = 0; li < FIB_LEVELS.length; li++) {
          const lv = FIB_LEVELS[li];
          const y = yOf(p1 + (p2 - p1) * lv);
          if (y == null) continue;
          ops.push({
            t: 'seg', a: { x: x1, y: y }, b: { x: x2, y: y },
            color: rgba(col, (lv === 0 || lv === 1) ? 0.95 : 0.62), width: lw, dash: dashOf(d.style),
          });
          ops.push({
            t: 'tag', x: x2 + 4, y: y,
            text: lv.toFixed(3) + '  ' + fmt(p1 + (p2 - p1) * lv, dec), color: col, align: 'left',
          });
        }
      } else if (d.type === 'text') {
        ops.push({ t: 'txt', x: pts[0].x, y: pts[0].y, text: d.text || '', color: col });
      }

      if (sel) {
        for (let j = 0; j < pts.length; j++) {
          ops.push({ t: 'handle', x: pts[j].x, y: pts[j].y, color: col });
        }
      }
    }

    // ── 测量框（Shift + 拖拽）──
    const ms = st.measure;
    if (ms && ms.lines && ms.lines.length) {
      const mx1 = timeToX(ms.t1), mx2 = timeToX(ms.t2);
      const my1 = yOf(ms.p1), my2 = yOf(ms.p2);
      if (mx1 != null && mx2 != null && my1 != null && my2 != null) {
        ops.push({ t: 'mrect', x1: mx1, y1: my1, x2: mx2, y2: my2 });
        ops.push({ t: 'mline', x1: mx1, y1: my1, x2: mx2, y2: my2 });
        ops.push({ t: 'mlabel', x: mx2, y: my2, lines: ms.lines, up: ms.p2 >= ms.p1 });
      }
    }

    this._ops = ops;
  }

  renderer() { return new OverlayRenderer(this); }
  zOrder() { return 'top'; }
}

/* ─────────────────────────── 渲染器 ─────────────────────────── */

class OverlayRenderer {
  constructor(view) { this._v = view; }

  draw(target) {
    const v = this._v;
    target.useBitmapCoordinateSpace(function (scope) {
      const ctx = scope.context;
      const hr = scope.horizontalPixelRatio;
      const vr = scope.verticalPixelRatio;

      // ── FVG 盒 ──
      for (let k = 0; k < v._boxes.length; k++) {
        const b = v._boxes[k];
        const x = b.x * hr, y = b.y * vr, w = b.w * hr, h = b.h * vr;
        if (w < 1 || h < 1) continue;
        ctx.fillStyle = b.fill;
        ctx.fillRect(x, y, w, h);
        if (b.border) {
          ctx.strokeStyle = b.border;
          ctx.lineWidth = Math.max(1, vr);
          ctx.strokeRect(x + 0.5, y + 0.5, Math.max(0, w - 1), Math.max(0, h - 1));
        }
        if (b.text && w > 30 && h > 13) {
          ctx.fillStyle = b.textColor;
          ctx.font = Math.round(10 * vr) + 'px ' + FONT;
          ctx.textAlign = 'center';
          ctx.textBaseline = 'middle';
          ctx.fillText(b.text, x + w / 2, y + h / 2);
        }
      }

      // ── 预测折线 ──
      for (let k = 0; k < v._paths.length; k++) {
        const pa = v._paths[k];
        ctx.beginPath();
        for (let j = 0; j < pa.pts.length; j++) {
          const px = pa.pts[j].x * hr, py = pa.pts[j].y * vr;
          if (j === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
        }
        ctx.strokeStyle = pa.color;
        ctx.lineWidth = Math.max(1, pa.width * vr);
        ctx.lineJoin = 'round';
        ctx.lineCap = 'round';
        if (pa.dash) ctx.setLineDash(pa.dash.map(function (d) { return d * hr; }));
        else ctx.setLineDash([]);
        ctx.stroke();
        ctx.setLineDash([]);
      }

      // ── 手绘图形 ──
      for (let k = 0; k < v._ops.length; k++) {
        const o = v._ops[k];
        if (o.t === 'seg') {
          ctx.beginPath();
          ctx.moveTo(o.a.x * hr, o.a.y * vr);
          ctx.lineTo(o.b.x * hr, o.b.y * vr);
          ctx.strokeStyle = o.color;
          ctx.lineWidth = Math.max(1, o.width * vr);
          ctx.setLineDash(o.dash ? o.dash.map(function (d) { return d * hr; }) : []);
          ctx.stroke();
          ctx.setLineDash([]);
        } else if (o.t === 'rect') {
          ctx.fillStyle = o.fill;
          ctx.fillRect(o.x * hr, o.y * vr, o.w * hr, o.h * vr);
          ctx.strokeStyle = o.color;
          ctx.lineWidth = Math.max(1, o.width * vr);
          ctx.setLineDash(o.dash ? o.dash.map(function (d) { return d * hr; }) : []);
          ctx.strokeRect(o.x * hr + 0.5, o.y * vr + 0.5, Math.max(0, o.w * hr - 1), Math.max(0, o.h * vr - 1));
          ctx.setLineDash([]);
        } else if (o.t === 'mrect') {
          const x = Math.min(o.x1, o.x2) * hr, y = Math.min(o.y1, o.y2) * vr;
          const w = Math.abs(o.x2 - o.x1) * hr, h = Math.abs(o.y2 - o.y1) * vr;
          ctx.fillStyle = 'rgba(41,98,255,0.10)';
          ctx.fillRect(x, y, w, h);
          ctx.strokeStyle = 'rgba(41,98,255,0.55)';
          ctx.lineWidth = Math.max(1, vr);
          ctx.strokeRect(x + 0.5, y + 0.5, Math.max(0, w - 1), Math.max(0, h - 1));
        } else if (o.t === 'mline') {
          ctx.beginPath();
          ctx.moveTo(o.x1 * hr, o.y1 * vr);
          ctx.lineTo(o.x2 * hr, o.y2 * vr);
          ctx.strokeStyle = 'rgba(41,98,255,0.85)';
          ctx.lineWidth = Math.max(1, 1.2 * vr);
          ctx.setLineDash([]);
          ctx.stroke();
          // 两端小圆点
          [o.x1, o.x2].forEach(function (px, idx) {
            ctx.beginPath();
            ctx.arc(px * hr, (idx ? o.y2 : o.y1) * vr, 3 * vr, 0, Math.PI * 2);
            ctx.fillStyle = '#2962ff';
            ctx.fill();
          });
        } else if (o.t === 'mlabel') {
          const fs = 11.5 * vr;
          ctx.font = '600 ' + Math.round(fs) + 'px ' + FONT;
          let wMax = 0;
          for (let i = 0; i < o.lines.length; i++) {
            wMax = Math.max(wMax, ctx.measureText(o.lines[i]).width);
          }
          const padX = 8 * hr, padY = 6 * vr, lh = fs * 1.45;
          const bw = wMax + padX * 2;
          const bh = o.lines.length * lh + padY * 2;
          let bx = o.x * hr + 10 * hr;
          let by = o.y * vr - bh / 2;
          if (bx + bw > ctx.canvas.width - 6 * hr) bx = o.x * hr - bw - 10 * hr;
          if (by < 4 * vr) by = 4 * vr;
          if (by + bh > ctx.canvas.height - 4 * vr) by = ctx.canvas.height - 4 * vr - bh;

          ctx.fillStyle = '#2962ff';
          roundRect(ctx, bx, by, bw, bh, 3 * vr);
          ctx.fill();

          ctx.fillStyle = '#ffffff';
          ctx.textAlign = 'left';
          ctx.textBaseline = 'top';
          for (let i = 0; i < o.lines.length; i++) {
            ctx.font = (i === 0 ? '600 ' : '400 ') + Math.round(fs) + 'px ' + FONT;
            ctx.fillText(o.lines[i], bx + padX, by + padY + i * lh);
          }
        } else if (o.t === 'tag') {
          ctx.font = Math.round(10 * vr) + 'px ' + FONT;
          ctx.textBaseline = 'middle';
          ctx.textAlign = 'left';
          const tw = ctx.measureText(o.text).width;
          const padX = 4 * hr;
          const bx = o.align === 'right' ? (o.x * hr - tw - padX * 2) : (o.x * hr);
          const by = o.y * vr - 8 * vr;
          ctx.fillStyle = v._ui.tagBg || 'rgba(11,14,19,0.78)';
          ctx.fillRect(bx, by, tw + padX * 2, 16 * vr);
          ctx.fillStyle = o.color;
          ctx.fillText(o.text, bx + padX, by + 8 * vr);
        } else if (o.t === 'txt') {
          ctx.font = Math.round(12 * vr) + 'px ' + FONT;
          ctx.textAlign = 'left';
          ctx.textBaseline = 'middle';
          const tw = ctx.measureText(o.text).width;
          ctx.fillStyle = v._ui.textBg || 'rgba(11,14,19,0.72)';
          ctx.fillRect(o.x * hr - 3 * hr, o.y * vr - 9 * vr, tw + 6 * hr, 18 * vr);
          ctx.fillStyle = o.color;
          ctx.fillText(o.text, o.x * hr, o.y * vr);
        } else if (o.t === 'handle') {
          ctx.beginPath();
          ctx.arc(o.x * hr, o.y * vr, 3.6 * vr, 0, Math.PI * 2);
          ctx.fillStyle = v._ui.handleFill || '#0b0e13';
          ctx.fill();
          ctx.strokeStyle = o.color;
          ctx.lineWidth = Math.max(1.4, 1.4 * vr);
          ctx.stroke();
        }
      }

      // ── 斜率标签 ──
      for (let k = 0; k < v._labels.length; k++) {
        const l = v._labels[k];
        const padX = 6 * hr, padY = 4 * vr;
        ctx.font = Math.round(11 * vr) + 'px ' + FONT;
        const tw = ctx.measureText(l.text).width;
        const bw = tw + padX * 2;
        const bh = 11 * vr + padY * 2;
        const bx0 = l.x * hr + 4 * hr;
        const limit = ctx.canvas.width - 4 * hr;
        const bx = (bx0 + bw > limit) ? (l.x * hr - bw - 4 * hr) : bx0;
        const by = l.y * vr - bh / 2;

        ctx.fillStyle = v._ui.labelBg || 'rgba(13,17,23,0.82)';
        roundRect(ctx, bx, by, bw, bh, 4 * vr);
        ctx.fill();

        ctx.strokeStyle = l.color;
        ctx.lineWidth = Math.max(1, vr);
        roundRect(ctx, bx, by, bw, bh, 4 * vr);
        ctx.stroke();

        ctx.fillStyle = l.color;
        ctx.textAlign = 'left';
        ctx.textBaseline = 'middle';
        ctx.fillText(l.text, bx + padX, by + bh / 2);
      }
    });
  }
}

/* ─────────────────────────── 图元本体 ─────────────────────────── */

class OverlayPrimitive {
  constructor() {
    this._state = {
      boxes: [], paths: [], labels: [], drawings: [], selectedId: null,
      lastIndex: 0, lastTime: 0, barInterval: 0, timeIndex: null, decimals: 2,
    };
    this._view = new OverlayView(this);
    this._chart = null;
    this._series = null;
    this._requestUpdate = null;
  }

  attached(param) {
    this._chart = param.chart;
    this._series = param.series;
    this._requestUpdate = param.requestUpdate;
  }

  detached() {
    this._chart = null;
    this._series = null;
    this._requestUpdate = null;
  }

  setState(state) {
    this._state = state;
    if (this._requestUpdate) this._requestUpdate();
  }

  paneViews() { return [this._view]; }

  updateAllViews() { this._view.update(); }

  // 只把预测线纳入自动缩放；手绘图形不参与，避免画一根远端的线把价格轴撑爆
  autoscaleInfo() {
    const st = this._state;
    if (!st) return null;
    let min = Infinity, max = -Infinity;
    const paths = st.paths || [];
    for (let k = 0; k < paths.length; k++) {
      const pts = paths[k].points;
      for (let j = 0; j < pts.length; j++) {
        const v = pts[j].v;
        if (!isFinite(v)) continue;
        if (v < min) min = v;
        if (v > max) max = v;
      }
    }
    if (!isFinite(min) || !isFinite(max) || min === max) return null;
    const pad = (max - min) * 0.02;
    return { priceRange: { minValue: min - pad, maxValue: max + pad } };
  }
}

OverlayPrimitive.FIB_LEVELS = FIB_LEVELS;


export { OverlayPrimitive };
