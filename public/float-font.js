/* 悬浮窗字号
   一个倍率管所有浮窗（互动动态 / 势力盘 / 玩法与礼物）的字。
   浮窗样式里每个字号都写成 calc(Npx * var(--fms-fs))，所以这里只改一个 CSS 变量。
   值存在 localStorage（和主题一个路子，各窗口同源共享），
   主界面拖完滑块再用 fms-font-scale 事件推给已经开着的窗，改完立刻见影。 */
(function () {
  const KEY = 'fms-float-scale';
  const MIN = 0.8;
  const MAX = 2;
  const DEF = 1;

  function clamp(v) {
    const n = Number(v);
    if (!Number.isFinite(n)) return DEF;
    return Math.min(MAX, Math.max(MIN, Math.round(n * 100) / 100));
  }

  function read() {
    try {
      return clamp(parseFloat(localStorage.getItem(KEY)));
    } catch {
      return DEF;
    }
  }

  function apply(v) {
    const scale = clamp(v);
    document.documentElement.style.setProperty('--fms-fs', String(scale));
    return scale;
  }

  window.FMSFloatFont = {
    get: read,
    apply,
    set(v) {
      const scale = apply(v);
      try {
        localStorage.setItem(KEY, String(scale));
      } catch {}
      return scale;
    },
  };

  // 先把字号落下去，再让窗口画第一帧，避免先小一下再蹦大
  apply(read());

  // 主界面改了字号：已经开着的窗立刻跟上
  try {
    window.__TAURI__?.event
      ?.listen('fms-font-scale', (event) => apply(event.payload))
      .catch(() => {});
  } catch {}

  // 兜底：事件没送到（权限没配全之类）也每 2 秒对一次 localStorage
  let last = String(read());
  setInterval(() => {
    const now = String(read());
    if (now !== last) {
      last = now;
      apply(now);
    }
  }, 2000);
})();
