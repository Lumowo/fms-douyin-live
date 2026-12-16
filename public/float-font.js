/* 悬浮窗字号
   一个倍率管所有浮窗（互动动态 / 势力盘 / 玩法与礼物）的字。
   浮窗样式里每个字号都写成 calc(Npx * var(--fms-fs))，所以这里只改一个 CSS 变量。
   值存在 localStorage（和主题一个路子，各窗口同源共享），
   主界面拖完滑块再用 fms-font-scale 事件推给已经开着的窗，改完立刻见影。

   直播中不用切回主控台：鼠标停在浮窗上按住 Ctrl 滚轮，
   或 Ctrl + / - 直接调，Ctrl + 0 回 100%，改完同样广播给其他窗。 */
(function () {
  const KEY = 'fms-float-scale';
  const MIN = 0.8;
  const MAX = 2;
  const DEF = 1;
  const STEP = 0.05;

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

  function save(scale) {
    try {
      localStorage.setItem(KEY, String(scale));
    } catch {}
    return scale;
  }

  function broadcast(scale) {
    try {
      window.__TAURI__?.event?.emit('fms-font-scale', scale).catch(() => {});
    } catch {}
  }

  // 调的时候右上角闪一下当前倍率，直播里也能确认调到多少
  let badge = null;
  let badgeTimer = 0;
  function flash(scale) {
    try {
      if (!badge) {
        badge = document.createElement('div');
        badge.style.cssText = [
          'position:fixed', 'right:12px', 'top:10px', 'z-index:2147483000',
          'padding:2px 9px', 'border-radius:999px',
          'font:600 12px/1.7 system-ui,-apple-system,sans-serif',
          'color:#FFF8EC', 'background:rgba(58,47,34,.8)',
          'box-shadow:0 2px 10px rgba(0,0,0,.28)',
          'pointer-events:none', 'opacity:0', 'transition:opacity .22s'
        ].join(';');
        document.body.appendChild(badge);
      }
      badge.textContent = '字号 ' + Math.round(scale * 100) + '%';
      badge.style.opacity = '1';
      clearTimeout(badgeTimer);
      badgeTimer = setTimeout(() => {
        badge.style.opacity = '0';
      }, 1100);
    } catch {}
  }

  function set(v) {
    return save(apply(v));
  }

  function nudge(delta) {
    const scale = set(read() + delta);
    broadcast(scale);
    flash(scale);
    return scale;
  }

  window.FMSFloatFont = {
    get: read,
    apply,
    set(v) {
      const scale = set(v);
      broadcast(scale);
      return scale;
    },
    nudge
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

  // 直播中直接调：Ctrl + 滚轮
  document.addEventListener(
    'wheel',
    (event) => {
      if (!event.ctrlKey) return;
      event.preventDefault();
      event.stopPropagation();
      nudge(event.deltaY < 0 ? STEP : -STEP);
    },
    { passive: false }
  );

  // 键盘：Ctrl + / - 逐档，Ctrl + 0 回默认
  document.addEventListener('keydown', (event) => {
    if (!event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.key === '=' || event.key === '+') {
      event.preventDefault();
      nudge(STEP);
    } else if (event.key === '-' || event.key === '_') {
      event.preventDefault();
      nudge(-STEP);
    } else if (event.key === '0') {
      event.preventDefault();
      const scale = set(DEF);
      broadcast(scale);
      flash(scale);
    }
  });
})();
