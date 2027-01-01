/* FVG 0.618 二次回踩警报
 *
 * 扫描在 Rust 服务端跑（全部永续合约，服务端复用 K 线缓存 + 实时价修补当前 K 线），
 * 这里只负责：把用户配置（开关 / 周期 / 系统通知 / 提示音）同步给服务端，
 * 展示当前活跃命中列表，并在 SSE 推来「新触发」时弹提示 + 蜂鸣 + 系统通知。
 *
 * 命中含义：
 *   看涨 FVG（bull）→ 价格两次回踩 0.618 且守住 → 做多机会
 *   看跌 FVG（bear）→ 价格两次反弹到 0.618 且没站上 → 做空机会
 */

import { state, save, dpOf } from '../core/store.js';
import { api } from '../core/api.js';
import { beep } from '../core/beep.js';
import { fmtPrice, fmtCompact } from '../core/fmt.js';

const IV_OPTS = ['1h', '4h', '1d'];
const MAX_ROWS = 200;

const dirLabel = (d) => (d === 'bull' ? '做多' : '做空');

function hitKey(h) {
  return `${h.s}|${h.iv}|${h.dir}|${h.start}`;
}

function fmtTouchTime(ms) {
  const d = new Date(ms);
  const p2 = (n) => String(n).padStart(2, '0');
  return `${p2(d.getMonth() + 1)}/${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`;
}

export class FvgAlerts {
  constructor(root, ctx = {}) {
    this.root = root;
    this.ctx = ctx;
    this.hits = [];
    this.scanning = false;
    this.done = 0;
    this.total = 0;
    this.freshKeys = new Set();
    this.loaded = false;

    if (!state.fvgAlert) state.fvgAlert = { on: true, iv: '4h', sys: false, sound: true, sort: 'qv', dir: -1 };
    const cfg = state.fvgAlert;
    if (!IV_OPTS.includes(cfg.iv)) cfg.iv = '4h';
    if (typeof cfg.on !== 'boolean') cfg.on = true;
    if (typeof cfg.sound !== 'boolean') cfg.sound = true;
    if (!['qv', 'recent', 'dist', 'gap'].includes(cfg.sort)) cfg.sort = 'qv';
    if (cfg.dir !== 1 && cfg.dir !== -1) cfg.dir = cfg.sort === 'dist' ? 1 : -1;

    this.listEl = root.querySelector('#fa-list');
    this.onEl = root.querySelector('#fa-on');
    this.sysEl = root.querySelector('#fa-sys');
    this.soundEl = root.querySelector('#fa-sound');
    this.countEl = root.querySelector('#fa-count');
    this.ivBar = root.querySelector('#fa-iv');
    this.sortBar = root.querySelector('#fa-sort');

    this.onEl.addEventListener('change', () => {
      cfg.on = this.onEl.checked;
      if (save) save();
      this.pushConfig();
      if (!cfg.on) {
        this.hits = [];
        this.scanning = false;
        this.freshKeys.clear();
      } else {
        this.scanning = true;
        this.done = 0;
        this.total = 0;
      }
      this.syncUI();
      this.render();
      this.updateBadge();
    });

    this.soundEl.addEventListener('change', () => {
      cfg.sound = this.soundEl.checked;
      if (save) save();
      this.syncUI();
    });

    if (this.ivBar) {
      this.ivBar.addEventListener('click', (e) => {
        const b = e.target.closest('button[data-iv]');
        if (!b || !IV_OPTS.includes(b.dataset.iv)) return;
        if (cfg.iv === b.dataset.iv) return;
        cfg.iv = b.dataset.iv;
        if (save) save();
        this.hits = [];
        this.freshKeys.clear();
        this.scanning = true;
        this.done = 0;
        this.total = 0;
        this.pushConfig();
        this.syncUI();
        this.render();
        this.updateBadge();
      });
    }

    if (this.sortBar) {
      this.sortBar.addEventListener('click', (e) => {
        const b = e.target.closest('button[data-sort]');
        if (!b) return;
        const v = ['qv', 'recent', 'dist', 'gap'].includes(b.dataset.sort) ? b.dataset.sort : 'qv';
        if (cfg.sort === v) {
          // 再点一次当前排序列：升降序互换
          cfg.dir = cfg.dir === -1 ? 1 : -1;
        } else {
          cfg.sort = v;
          // 默认方向：成交额从大到小（↓）、最近回踩从新到旧（↓）、距 0.618 由近到远（↑）、缺口从大到小（↓）
          cfg.dir = v === 'dist' ? 1 : -1;
        }
        if (save) save();
        this.syncUI();
        this.render();
      });
    }

    // 系统通知开关：要授权，被拒就自动弹回去
    if (this.sysEl) {
      this.sysEl.checked = !!cfg.sys && 'Notification' in window && Notification.permission === 'granted';
      this.sysEl.addEventListener('change', async () => {
        if (!this.sysEl.checked) {
          cfg.sys = false;
          if (save) save();
          return;
        }
        if (!('Notification' in window)) {
          this.sysEl.checked = false;
          if (this.ctx.toast) this.ctx.toast('这个浏览器不支持系统通知');
          return;
        }
        let perm = Notification.permission;
        if (perm === 'default') {
          try { perm = await Notification.requestPermission(); } catch (e) { perm = 'denied'; }
        }
        if (perm !== 'granted') {
          this.sysEl.checked = false;
          cfg.sys = false;
          if (save) save();
          if (this.ctx.toast) this.ctx.toast('系统通知被浏览器拦下了，地址栏左侧可以放行');
          return;
        }
        cfg.sys = true;
        if (save) save();
        if (this.ctx.toast) this.ctx.toast('FVG 警报会弹系统通知');
      });
    }

    root.querySelector('#fa-close').addEventListener('click', () => this.close());
    root.addEventListener('click', (e) => {
      if (e.target.id === 'fvgalert') this.close();
    });

    this.listEl.addEventListener('click', (e) => {
      const row = e.target.closest('.fa-row');
      if (!row) return;
      const hit = this.hits.find((h) => hitKey(h) === row.dataset.key);
      if (!hit) return;
      this.close();
      if (this.ctx.onPick) this.ctx.onPick(hit);
    });

    this.syncUI();
    this.init();
  }

  /** 启动时先读服务端配置：老版本没把 fvgAlert 写进 localStorage，直接推本地默认会覆盖用户选好的周期 */
  async init() {
    const d = await api.fvgScan();
    if (d && d.iv && IV_OPTS.includes(d.iv)) {
      const cfg = state.fvgAlert;
      if (cfg.iv !== d.iv || (typeof d.on === 'boolean' && cfg.on !== d.on)) {
        cfg.iv = d.iv;
        if (typeof d.on === 'boolean') cfg.on = d.on;
        if (save) save();
      }
      this.applyState(d, null);
      this.pushConfig();
    } else {
      this.pushConfig();
      this.refresh();
    }
  }

  pushConfig() {
    const cfg = state.fvgAlert;
    api.setFvgScan({ on: cfg.on, interval: cfg.iv });
  }

  async refresh() {
    const d = await api.fvgScan();
    if (d) this.applyState(d, null);
  }

  /** SSE 或首次拉取回来的状态 */
  applyState(d, fresh) {
    if (!d) return;
    // 服务端周期被别的端改过时，以服务端为准（避免界面和服务端各扫各的）
    if (d.iv && IV_OPTS.includes(d.iv) && d.iv !== state.fvgAlert.iv) {
      state.fvgAlert.iv = d.iv;
      if (save) save();
    }
    if (typeof d.on === 'boolean' && d.on !== state.fvgAlert.on) {
      state.fvgAlert.on = d.on;
      if (save) save();
    }
    this.hits = Array.isArray(d.hits) ? d.hits : [];
    this.scanning = !!d.scanning;
    this.done = d.done || 0;
    this.total = d.total || 0;
    this.loaded = true;
    if (Array.isArray(fresh)) {
      this.freshKeys = new Set(fresh.map(hitKey));
      if (fresh.length) this.notify(fresh);
    }
    this.syncUI();
    this.updateBadge();
    if (this.isOpen()) this.render();
  }

  applyProgress(d) {
    if (!d) return;
    if (d.iv && d.iv !== state.fvgAlert.iv) return;
    this.scanning = true;
    this.done = d.done || 0;
    this.total = d.total || 0;
    if (this.isOpen()) {
      this.renderCount();
      if (!this.hits.length) this.renderList();
    }
  }

  isOpen() {
    return !this.root.classList.contains('hidden');
  }

  open() {
    this.root.classList.remove('hidden');
    this.render();
    this.refresh();
  }

  close() {
    this.root.classList.add('hidden');
  }

  syncUI() {
    const cfg = state.fvgAlert;
    if (this.onEl) this.onEl.checked = !!cfg.on;
    if (this.soundEl) this.soundEl.checked = !!cfg.sound;
    if (this.sysEl) {
      this.sysEl.checked = !!cfg.sys && 'Notification' in window && Notification.permission === 'granted';
    }
    if (this.ivBar) {
      this.ivBar.querySelectorAll('button[data-iv]').forEach((b) => {
        b.classList.toggle('on', b.dataset.iv === cfg.iv);
      });
    }
    if (this.sortBar) {
      const names = { qv: '成交额', recent: '最近回踩', dist: '距0.618', gap: '缺口' };
      this.sortBar.querySelectorAll('button[data-sort]').forEach((b) => {
        const on = b.dataset.sort === cfg.sort;
        b.classList.toggle('on', on);
        // 当前排序列带方向箭头：↓ 降序（大到小 / 新到旧 / 远到近），↑ 升序（小到大 / 旧到新 / 近到远）
        b.textContent = (names[b.dataset.sort] || b.dataset.sort) + (on ? (cfg.dir === 1 ? ' ↑' : ' ↓') : '');
        b.title = on ? '再点一次切换升序 / 降序' : '';
      });
    }
  }

  updateBadge() {
    if (this.ctx.onBadge) this.ctx.onBadge(state.fvgAlert.on ? this.hits.length : 0);
  }

  notify(fresh) {
    if (!state.fvgAlert.on || !fresh.length) return;
    if (state.fvgAlert.sound) beep();

    if (fresh.length === 1) {
      const h = fresh[0];
      if (this.ctx.toast) {
        this.ctx.toast(`${h.b} ${dirLabel(h.dir)} · ${h.iv} FVG 0.618 二次回踩`, {
          label: '看大图',
          onClick: () => { if (this.ctx.onPick) this.ctx.onPick(h); },
        });
      }
    } else if (this.ctx.toast) {
      const names = fresh.slice(0, 3).map((h) => `${h.b}${dirLabel(h.dir)}`).join('、');
      this.ctx.toast(`${names}${fresh.length > 3 ? ` 等 ${fresh.length} 个` : ''} FVG 0.618 二次回踩`, {
        label: '查看',
        onClick: () => this.open(),
      });
    }

    if (state.fvgAlert.sys && 'Notification' in window && Notification.permission === 'granted') {
      for (const h of fresh.slice(0, 4)) {
        try {
          const dp = dpOf(h.s);
          const n = new Notification(`FVG 0.618 二次回踩 · ${h.b} ${dirLabel(h.dir)}`, {
            body: `${h.iv} · 0.618 位 ${fmtPrice(h.level, dp)} · 第 ${h.touches} 次回踩 · 现价 ${fmtPrice(h.price, dp)}`,
            tag: 'bterm-fvg-' + hitKey(h),
            silent: true,
          });
          n.onclick = () => {
            window.focus();
            if (this.ctx.onPick) this.ctx.onPick(h);
            n.close();
          };
        } catch (e) { /* 平台不支持就算了，页面内提示还在 */ }
      }
    }
  }

  renderCount() {
    if (!this.countEl) return;
    const cfg = state.fvgAlert;
    if (!cfg.on) {
      this.countEl.textContent = '已关闭';
      return;
    }
    if (this.scanning && !this.hits.length) {
      const prog = this.total ? `${this.done}/${this.total}` : '';
      this.countEl.textContent = `扫描中 ${prog}`.trim();
      return;
    }
    if (!this.loaded) {
      this.countEl.textContent = '读取中…';
      return;
    }
    this.countEl.textContent = `${this.hits.length} 个活跃 · ${cfg.iv}${this.scanning ? ' · 刷新中' : ''}`;
  }

  render() {
    if (!this.isOpen()) return;
    this.renderCount();
    this.renderList();
  }

  renderList() {
    if (!this.listEl) return;
    const cfg = state.fvgAlert;
    if (!cfg.on) {
      this.listEl.innerHTML = '<div class="al-empty">FVG 0.618 二次回踩警报已关闭<br><span style="opacity:.7">打开开关后会在后台扫描全部永续合约</span></div>';
      return;
    }
    if (!this.hits.length) {
      if (this.scanning) {
        const prog = this.total ? `${this.done} / ${this.total}` : '准备中';
        this.listEl.innerHTML = `<div class="al-empty">正在扫描全部永续合约…<br><span style="opacity:.7">${prog} · ${cfg.iv}</span></div>`;
      } else {
        this.listEl.innerHTML = `<div class="al-empty">暂未发现两次回踩 0.618 的 FVG<br><span style="opacity:.7">新出现二次回踩时会自动提醒；当前周期 ${cfg.iv}</span></div>`;
      }
      return;
    }

    const mode = ['recent', 'dist', 'gap'].includes(cfg.sort) ? cfg.sort : 'qv';
    const dir = cfg.dir === 1 ? 1 : -1;
    const distOf = (h) => (h.level ? Math.abs((h.price - h.level) / h.level) : Infinity);
    const gapOf = (h) => (h.gap_pct != null ? h.gap_pct : (h.level ? ((h.top - h.bot) / h.level) * 100 : 0));
    // 主排序值：成交额 / 最近回踩时间 / 距 0.618 的百分比距离 / 缺口大小%；dir=-1 降序，dir=1 升序
    const valOf = (h) => (mode === 'recent' ? (h.last_touch || 0) : mode === 'dist' ? distOf(h) : mode === 'gap' ? gapOf(h) : (h.qv || 0));
    const rows = this.hits.slice().sort((a, b) => {
      const d = valOf(a) - valOf(b);
      if (d !== 0) return d * dir;
      // 主排序值相同：成交额大的在前，再按最近回踩
      const dq = (b.qv || 0) - (a.qv || 0);
      if (dq !== 0) return dq;
      return (b.last_touch || 0) - (a.last_touch || 0);
    }).slice(0, MAX_ROWS);

    this.listEl.innerHTML = rows.map((h) => {
      const dp = dpOf(h.s);
      const cls = h.dir === 'bull' ? 'bull' : 'bear';
      const fresh = this.freshKeys.has(hitKey(h)) ? ' fresh' : '';
      const distPct = h.level ? ((h.price - h.level) / h.level) * 100 : 0;
      const distTxt = (distPct > 0 ? '+' : '') + distPct.toFixed(2) + '%';
      const gapTxt = (h.gap_pct != null ? h.gap_pct : (h.level ? ((h.top - h.bot) / h.level) * 100 : 0)).toFixed(2) + '%';
      return `<div class="fa-row${fresh}" data-key="${hitKey(h)}">
        <span class="fa-sym">${h.b}<i>${h.mkt === 'perp' ? '永续' : '现货'}</i></span>
        <span class="fa-dir ${cls}">${dirLabel(h.dir)}</span>
        <span class="fa-num">${gapTxt}</span>
        <span class="fa-num">${fmtPrice(h.level, dp)}</span>
        <span class="fa-num">${fmtPrice(h.price, dp)}</span>
        <span class="fa-num ${distPct > 0 ? 'up' : distPct < 0 ? 'down' : 'flat'}">${distTxt}</span>
        <span class="fa-num">第 ${h.touches} 次</span>
        <span class="fa-iv">${h.iv}</span>
        <span class="fa-num muted">${fmtCompact(h.qv)}</span>
        <span class="fa-t">${fmtTouchTime(h.last_touch)}</span>
      </div>`;
    }).join('');
  }
}
