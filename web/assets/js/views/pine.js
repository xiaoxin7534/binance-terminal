/* FVG 指标编辑器（参数 + Pine 脚本）
 *
 * 说明：Pine Script 是 TradingView 的专有语言，桌面端没有官方运行时，
 * 不能直接执行任意 Pine 脚本。这里保存用户的 Pine 源码，实际运行的是
 * 逐行移植的等效 JS 实现（fvg-ind.js / fvg-model.js / fvg-overlay.js）。
 * 参数面板改动会立即生效并写进 localStorage。
 */

import { state, save } from '../core/store.js';
import { FVG_DEFAULTS } from '../core/fvg-model.js';

const PINE_KEY = 'binance-terminal.fvg.pine';
const PINE_URL = 'assets/data/fvg.pine';

const SCHEMA = [
  {
    group: '① FVG 缺口',
    items: [
      { k: 'showFVG', t: 'bool', label: '显示 FVG 缺口' },
      { k: 'showBull', t: 'bool', label: '看涨 FVG（下方缺口）' },
      { k: 'showBear', t: 'bool', label: '看跌 FVG（上方缺口）' },
      { k: 'maxBoxes', t: 'int', label: '最多保留', min: 1, max: 200 },
      { k: 'minAtrMult', t: 'num', label: '最小缺口 ×ATR', min: 0, max: 5, step: 0.05 },
      { k: 'mitig', t: 'select', label: '失效判定', options: [['full', '完全回补'], ['ce', '50% CE'], ['touch', '触碰']] },
      { k: 'keepMitig', t: 'bool', label: '保留已失效缺口' },
      { k: 'extendRight', t: 'bool', label: '右侧延伸' },
      { k: 'showText', t: 'bool', label: '显示幅度 %' },
      { k: 'fadeAge', t: 'bool', label: '越旧越淡' },
      { k: 'transp', t: 'int', label: '填充透明度 %', min: 0, max: 100 },
      { k: 'colBull', t: 'color', label: '看涨颜色' },
      { k: 'colBear', t: 'color', label: '看跌颜色' },
    ],
  },
  {
    group: '② 均线 5 / 52 / 200',
    items: [
      { k: 'showMA', t: 'bool', label: '显示均线' },
      { k: 'maType', t: 'select', label: '平滑方式', options: [['smma', 'SMMA'], ['ema', 'EMA'], ['wma', 'WMA'], ['sma', 'SMA']] },
      { k: 'len5', t: 'int', label: '短快线周期', min: 1, max: 500 },
      { k: 'len52', t: 'int', label: '快线周期', min: 1, max: 500 },
      { k: 'len200', t: 'int', label: '慢线周期', min: 1, max: 1000 },
      { k: 'showEMA200', t: 'bool', label: '显示 EMA200' },
      { k: 'lenEMA200', t: 'int', label: 'EMA200 周期', min: 1, max: 1000 },
    ],
  },
  {
    group: '③ 均线预测外推',
    items: [
      { k: 'model', t: 'select', label: '模型', options: [['kalman', 'Kalman 局部线性'], ['linear', '线性'], ['linDamp', '阻尼线性'], ['quad', '二次回归'], ['quadDamp', '二次回归+阻尼']] },
      { k: 'projLen', t: 'int', label: '外推根数', min: 1, max: 200 },
      { k: 'phi', t: 'num', label: '阻尼 φ', min: 0.5, max: 1, step: 0.01 },
      { k: 'proj5', t: 'bool', label: 'MA5 预测' },
      { k: 'proj52', t: 'bool', label: 'MA52 预测' },
      { k: 'proj200', t: 'bool', label: 'MA200 预测' },
      { k: 'projEMA', t: 'bool', label: 'EMA200 预测' },
      { k: 'showSlopeTag', t: 'bool', label: '显示斜率标签' },
      { k: 'bandMode', t: 'select', label: '误差带', options: [['kalman', 'Kalman'], ['reg', '回归'], ['atr', 'ATR'], ['off', '关闭']] },
      { k: 'bandK', t: 'num', label: '误差带倍数', min: 0.1, max: 5, step: 0.1 },
      { k: 'useLog', t: 'bool', label: '在对数域拟合' },
    ],
  },
];

let els = null;
let onChange = () => {};
let codeLoaded = false;

function $(sel) { return document.querySelector(sel); }

function readCfg() {
  return { ...FVG_DEFAULTS, ...(state.fvg || {}) };
}

function renderParams() {
  const cfg = readCfg();
  const host = els.params;
  const parts = [];
  for (const g of SCHEMA) {
    parts.push(`<div class="pine-group"><div class="pine-gtitle">${g.group}</div><div class="pine-grid">`);
    for (const it of g.items) {
      const v = cfg[it.k];
      const id = 'fvg-p-' + it.k;
      if (it.t === 'bool') {
        parts.push(`<label class="pine-row pine-check" for="${id}"><input type="checkbox" id="${id}" data-k="${it.k}" data-t="bool"${v ? ' checked' : ''}><span>${it.label}</span></label>`);
      } else if (it.t === 'select') {
        const opts = it.options.map(([val, name]) => `<option value="${val}"${String(v) === val ? ' selected' : ''}>${name}</option>`).join('');
        parts.push(`<label class="pine-row" for="${id}"><span>${it.label}</span><select id="${id}" data-k="${it.k}" data-t="select">${opts}</select></label>`);
      } else if (it.t === 'color') {
        parts.push(`<label class="pine-row" for="${id}"><span>${it.label}</span><input type="color" id="${id}" data-k="${it.k}" data-t="color" value="${v || '#089981'}"></label>`);
      } else if (it.t === 'num') {
        parts.push(`<label class="pine-row" for="${id}"><span>${it.label}</span><input type="number" id="${id}" data-k="${it.k}" data-t="num" value="${v}" min="${it.min}" max="${it.max}" step="${it.step || 0.1}"></label>`);
      } else {
        parts.push(`<label class="pine-row" for="${id}"><span>${it.label}</span><input type="number" id="${id}" data-k="${it.k}" data-t="int" value="${v}" min="${it.min}" max="${it.max}" step="1"></label>`);
      }
    }
    parts.push('</div></div>');
  }
  host.innerHTML = parts.join('');
}

function onParamChange(e) {
  const el = e.target;
  const k = el.dataset.k;
  if (!k) return;
  const t = el.dataset.t;
  let v;
  if (t === 'bool') v = el.checked;
  else if (t === 'int') v = parseInt(el.value, 10);
  else if (t === 'num') v = parseFloat(el.value);
  else v = el.value;
  if ((t === 'int' || t === 'num') && !isFinite(v)) return;
  state.fvg = { ...readCfg(), [k]: v };
  save();
  onChange();
}

function updateGutter() {
  const code = els.code.value || '';
  const n = code.split('\n').length;
  const arr = new Array(n);
  for (let i = 0; i < n; i++) arr[i] = String(i + 1);
  els.gutter.textContent = arr.join('\n');
  els.gutter.scrollTop = els.code.scrollTop;
}

async function loadCode() {
  if (codeLoaded) return;
  codeLoaded = true;
  let txt = '';
  try { txt = localStorage.getItem(PINE_KEY) || ''; } catch (e) { /* ignore */ }
  if (!txt) {
    try {
      const r = await fetch(PINE_URL, { cache: 'no-store' });
      if (r.ok) txt = await r.text();
    } catch (e) { /* ignore */ }
  }
  els.code.value = txt;
  updateGutter();
}

function switchTab(name) {
  els.tabs.querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.ptab === name));
  els.paneParams.classList.toggle('hidden', name !== 'params');
  els.paneCode.classList.toggle('hidden', name !== 'code');
  if (name === 'code') { loadCode(); setTimeout(updateGutter, 0); }
}

export function initFvgPanel(opts) {
  onChange = (opts && opts.onChange) || (() => {});
  const mask = $('#pine-mask');
  if (!mask) return { open() {} };
  els = {
    mask,
    params: $('#pine-params'),
    code: $('#pine-code'),
    gutter: $('#pine-gutter'),
    tabs: $('#pine-tabs'),
    paneParams: mask.querySelector('[data-pane="params"]'),
    paneCode: mask.querySelector('[data-pane="code"]'),
    status: $('#pine-status'),
    reset: $('#pine-reset'),
    saveCode: $('#pine-save-code'),
    apply: $('#pine-apply'),
    close: $('#pine-close'),
  };

  els.params.addEventListener('change', onParamChange);
  els.params.addEventListener('input', (e) => { if (e.target.dataset.t !== 'bool') onParamChange(e); });

  els.tabs.addEventListener('click', (e) => {
    const b = e.target.closest('button[data-ptab]');
    if (b) switchTab(b.dataset.ptab);
  });

  els.code.addEventListener('input', () => {
    updateGutter();
    try { localStorage.setItem(PINE_KEY, els.code.value); } catch (e) { /* ignore */ }
    flash('脚本已保存到本地');
  });
  els.code.addEventListener('scroll', () => { els.gutter.scrollTop = els.code.scrollTop; });
  els.code.addEventListener('keydown', (e) => {
    if (e.key === 'Tab') {
      e.preventDefault();
      const s = els.code.selectionStart, t = els.code.selectionEnd;
      els.code.value = els.code.value.slice(0, s) + '  ' + els.code.value.slice(t);
      els.code.selectionStart = els.code.selectionEnd = s + 2;
      updateGutter();
    }
  });

  els.reset.addEventListener('click', () => {
    state.fvg = { ...FVG_DEFAULTS };
    save();
    renderParams();
    onChange();
    flash('已恢复默认参数');
  });
  els.saveCode.addEventListener('click', () => {
    try { localStorage.setItem(PINE_KEY, els.code.value); } catch (e) { /* ignore */ }
    flash('Pine 脚本已保存');
  });
  els.apply.addEventListener('click', () => close());
  els.close.addEventListener('click', () => close());
  mask.addEventListener('mousedown', (e) => { if (e.target === mask) close(); });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && !mask.classList.contains('hidden')) { e.stopPropagation(); close(); }
  }, true);

  let flashTimer = 0;
  function flash(msg) {
    if (!els.status) return;
    els.status.textContent = msg;
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => { if (els.status) els.status.textContent = ''; }, 1600);
  }

  function open() {
    renderParams();
    mask.classList.remove('hidden');
    switchTab('params');
  }
  function close() {
    mask.classList.add('hidden');
  }

  return { open, close };
}
