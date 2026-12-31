/* 提示音：短促的两声蜂鸣，不用音频文件
 * 资金费率告警和 FVG 告警共用；浏览器不允许播放时静默失败。 */

let actx = null;

export function beep() {
  try {
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) return;
    if (!actx) actx = new AC();
    const ctx = actx;
    if (ctx.state === 'suspended') ctx.resume();
    const play = (freq, delay) => {
      const o = ctx.createOscillator();
      const g = ctx.createGain();
      o.connect(g);
      g.connect(ctx.destination);
      o.type = 'sine';
      o.frequency.value = freq;
      const t0 = ctx.currentTime + delay;
      g.gain.setValueAtTime(0.0001, t0);
      g.gain.exponentialRampToValueAtTime(0.09, t0 + 0.012);
      g.gain.exponentialRampToValueAtTime(0.0001, t0 + 0.16);
      o.start(t0);
      o.stop(t0 + 0.18);
    };
    play(880, 0);
    play(1174, 0.19);
  } catch (e) { /* 浏览器不给放声音就算了 */ }
}
