// The hero of the website: the Sugento screen, drawn live by the browser.
// It mirrors the app's own demo (src/main.rs demo_tick, src/ui.rs, src/map.rs):
// same sizes, colours and timings. When the app's look changes, change the
// matching value here. Colours are named as in src/style.rs.
(() => {
  const root = document.getElementById('live');
  if (!root) return;

  // ---------------------------------------------------------------- colours
  const rgb = (r, g, b) => [r, g, b];
  const BG = rgb(0.043, 0.055, 0.078), PANEL = rgb(0.063, 0.078, 0.110), LANE = rgb(0.055, 0.070, 0.100);
  const CARD = rgb(0.086, 0.106, 0.149), CARD_HOVER = rgb(0.110, 0.133, 0.184);
  const TASK = rgb(0.112, 0.114, 0.122), TASK_LINE = rgb(0.185, 0.188, 0.204);
  const LINE = rgb(0.145, 0.173, 0.231), TEXT = rgb(0.918, 0.929, 0.953), MUTED = rgb(0.545, 0.584, 0.659);
  const BLUE = rgb(0.353, 0.635, 1.0), RED = rgb(1.0, 0.42, 0.341), ORANGE = rgb(0.961, 0.647, 0.141);
  const GREEN = rgb(0.239, 0.863, 0.518), VIOLET = rgb(0.545, 0.486, 0.965), CLAUDE = rgb(0.851, 0.467, 0.341);
  const WHITE = rgb(1, 1, 1), BLACK = rgb(0, 0, 0);
  const mix = (a, b, k) => [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
  const css = (c, a = 1) => `rgba(${Math.round(c[0] * 255)},${Math.round(c[1] * 255)},${Math.round(c[2] * 255)},${+a.toFixed(3)})`;
  const clamp = (v, a = 0, b = 1) => Math.max(a, Math.min(b, v));
  const smooth = k => k * k * (3 - 2 * k);

  // ------------------------------------------------------------------ sizes
  // The app window in its own units, and the zoom the Fit button picks.
  const W = 1538, H = 866, CHAT = 372, GRIP = 7, BAR = 64, PAD = 20, GAP = 20;
  const MAIN = W - CHAT - GRIP;
  const ZOOM = 0.72;
  const WIDTH = (MAIN - 2 * PAD) / ZOOM;         // room for the map and boards
  const BOARD = (WIDTH - 2 * GAP) / 3;
  const LANE_W = Math.floor((BOARD - 3) / 2);
  const LANE_H = Math.floor(((H - BAR - 1) / ZOOM - 2 * PAD - 214 - 6 - 1) / 2);
  const MAP_H = 214, CHIEF_Y = 48, LEAD_Y = 150, CHIEF_R = 28, LEAD_R = 18, CARD_H = 128;
  const FULL_H = MAP_H + 2 * LANE_H + 3;
  // Timings, as in src/main.rs.
  const TICK = 0.033, PULSE = 1.4, BIRTH = 2.5, LAND = 1.45, DIVE = 0.78, HOP = 0.35, SHRINK = 0.3;
  const GLOW = 3.2, GHOST = 1.75, ARRIVE = 0.5;
  const LANES = [['Building', BLUE, 'An agent is writing the code'], ['Checking', ORANGE, 'Pull request is open; checks and review are running'],
    ['Your call', RED, 'Waiting for a decision from you'], ['Ready to ship', GREEN, 'All green; merge when you like']];
  const REPOS = ['web', 'api', 'mobile'];
  const LEAD_BUSY = [false, false, true];
  const leadX = i => i * (BOARD + GAP) + BOARD / 2;

  // ------------------------------------------------------------------ icons
  const PATHS = {
    panelLeft: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>',
    panelRight: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/>',
    grid: '<rect x="4" y="4" width="7" height="7" rx="1.5"/><rect x="13" y="4" width="7" height="7" rx="1.5"/><rect x="4" y="13" width="7" height="7" rx="1.5"/><rect x="13" y="13" width="7" height="7" rx="1.5"/>',
    alert: '<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.4v.2"/>',
    folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
    eye: '<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>',
    fit: '<path d="M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4"/><rect x="8.5" y="8.5" width="7" height="7" rx="1"/>',
    refresh: '<path d="M20 11a8 8 0 0 0-14.9-3M4 5v3.5h3.5M4 13a8 8 0 0 0 14.9 3M20 19v-3.5h-3.5"/>',
    settings: '<path d="M4 7h8M16 7h4M4 17h4M12 17h8"/><circle cx="14" cy="7" r="2"/><circle cx="10" cy="17" r="2"/>',
    cpu: '<rect x="6" y="6" width="12" height="12" rx="2"/><path d="M10 10h4v4h-4zM9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3"/>',
    branch: '<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="8" r="2.2"/><path d="M6 8.2v7.6M18 10.2C18 14 8 12 6 15.8"/>',
    pr: '<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="18" r="2.2"/><path d="M6 8.2v7.6M18 15.8V10a3 3 0 0 0-3-3h-3M13.5 4.5 11 7l2.5 2.5"/>',
    merge: '<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="13" r="2.2"/><path d="M6 8.2v7.6M6 8.2c0 4 4 4.8 9.8 4.8"/>',
    open: '<path d="M7 17 17 7M9 7h8v8"/>',
    chat: '<path d="M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-7l-4.5 3.5V17H6a2 2 0 0 1-2-2z"/>',
    copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a1 1 0 0 1 1-1h9"/>',
    check: '<circle cx="12" cy="12" r="9"/><path d="M8 12.5l3 3 5-6"/>',
    right: '<path d="m9 6 6 6-6 6"/>',
    send: '<path d="M12 19V5M6 11l6-6 6 6"/>',
  };
  const ic = (name, size, color) => `<svg class="ic" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="${color}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${PATHS[name]}</svg>`;
  const spin = color => {
    let dots = '';
    for (let i = 0; i < 8; i++) {
      const a = i / 8 * Math.PI * 2;
      dots += `<circle cx="${(7 + Math.cos(a) * 4.78).toFixed(2)}" cy="${(7 + Math.sin(a) * 4.78).toFixed(2)}" r="1.8" style="animation-delay:${(i / 8 * 1.1 - 1.1).toFixed(3)}s"/>`;
    }
    return `<svg class="spin" width="14" height="14" viewBox="0 0 14 14" fill="${color}">${dots}</svg>`;
  };
  const esc = s => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');

  // ----------------------------------------------------------------- styles
  const style = document.createElement('style');
  style.textContent = `
#live{position:relative;overflow:hidden;aspect-ratio:${W}/${H};background:${css(BG)};user-select:none;-webkit-user-select:none;pointer-events:none;contain:strict}
#live *{box-sizing:border-box}
.lv{position:absolute;left:0;top:0;width:${W}px;height:${H}px;transform-origin:0 0;display:flex;color:${css(TEXT)};font:14px/1.3 "Segoe UI",system-ui,-apple-system,"Helvetica Neue",Arial,sans-serif;text-align:left;letter-spacing:0;-webkit-font-smoothing:antialiased}
.lv b{font-weight:700}.lv .ic,.lv .spin{flex:none;display:block}
.lv .mono{font-family:Consolas,ui-monospace,"SF Mono",Menlo,monospace}
.lv .row{display:flex;align-items:center}.lv .grow{flex:1;min-width:0}
.lv .hl{height:1px;background:${css(LINE)};flex:none}.lv .vl{width:1px;background:${css(LINE)};flex:none}
.lv .cut{white-space:nowrap;overflow:hidden}
.lv .spin circle{animation:lvspin 1.1s linear infinite}
@keyframes lvspin{from{opacity:1}to{opacity:.2}}
.lv-main{width:${MAIN}px;display:flex;flex-direction:column}
.lv-bar{height:${BAR}px;padding:0 ${PAD}px;gap:14px;flex:none}
.lv-ib{width:32px;height:32px;border-radius:8px;background:${css(CARD_HOVER)};border:1px solid ${css(LINE)};display:grid;place-items:center;flex:none}
.lv-seg{padding:2px;gap:4px;background:${css(PANEL)};border:1px solid ${css(LINE)};border-radius:12px}
.lv-seg>div{padding:5px 11px;gap:8px;font-size:13px;border:1px solid transparent;color:${css(MUTED)}}
.lv-nav{border-radius:9px}.lv-nav.on{background:${css(VIOLET, .16)};border-color:${css(VIOLET, .45)};color:${css(TEXT)}}
.lv-chip{border-radius:8px}.lv-chip.on{background:${css(CARD_HOVER)};border-color:${css(LINE)};color:${css(TEXT)}}
.lv-body{flex:1;position:relative;overflow:hidden}
.lv-zoom{position:absolute;left:${PAD}px;top:${PAD}px;width:${WIDTH}px;height:${FULL_H}px;transform:scale(${ZOOM});transform-origin:0 0}
.lv-zoom canvas{position:absolute;left:0;top:0;width:${WIDTH}px;height:${FULL_H}px}
.lv-boards{position:absolute;left:0;top:${MAP_H}px;display:flex;gap:${GAP}px}
.lv-board{width:${BOARD}px;border:1px solid ${css(LINE)};border-radius:14px;background:${css(mix(PANEL, WHITE, .03))};overflow:hidden}
.lv-lrow{height:${LANE_H}px;display:flex}
.lv-lane{width:${LANE_W}px;display:flex;flex-direction:column;position:relative;min-width:0;flex:none}.lv-lane:last-child{flex:1;width:0}
.lv-head{height:44px;padding:0 16px;gap:10px;flex:none}
.lv-ring{width:18px;height:18px;border-radius:9px;border:1px solid;display:grid;place-items:center;flex:none}
.lv-ring i{width:8px;height:8px;border-radius:4px}
.lv-head b{font-size:13px}.lv-count{font-size:12px;font-weight:700;padding:0 6px;border-radius:8px;border:1px solid}
.lv-cards{flex:1;overflow:hidden;padding:12px;display:flex;flex-direction:column;gap:10px}
.lv-hint{height:28px;padding:6px 4px;font-size:12px;color:${css(MUTED, .5)};flex:none}
.lv-cw{flex:none;overflow:hidden;min-width:0}
.lv-card{height:${CARD_H}px;border-radius:14px;border:1px solid ${css(TASK_LINE)};background:${css(TASK)};display:flex;flex-direction:column}
.lv-top{flex:1;padding:11px;overflow:hidden;display:flex;flex-direction:column;gap:9px;min-height:0}
.lv-ttl{height:38px;overflow:hidden;display:flex;gap:10px;flex:none}.lv-ttl b{font-size:14px;flex:1}
.lv-ava{width:28px;height:28px;border-radius:8px;background:${css(CLAUDE, .12)};border:1px solid ${css(CLAUDE, .32)};display:grid;place-items:center;flex:none}
.lv-br{gap:8px}.lv-br .grow{gap:6px;font-size:12px;color:${css(MUTED)}}
.lv-tag{font-size:11px;padding:1px 6px;border-radius:6px;color:${css(CLAUDE)};background:${css(CLAUDE, .10)};border:1px solid ${css(CLAUDE, .28)};flex:none}
.lv-div{height:1px;flex:none;background:${css(TASK_LINE)}}
.lv-foot{height:35px;padding:3px 11px 4px;gap:8px;font-size:12px;flex:none}
.lv-num{gap:4px}.lv-merge{gap:6px;padding:2px 8px;border-radius:8px;font-weight:700;border:1px solid transparent}
.lv-ans{font-size:12px;font-weight:700;padding:3px 9px;border-radius:7px;border:1px solid}
.lv-tool{padding:3px 8px;border-radius:7px;background:${css(BLUE, .14)};border:1px solid ${css(BLUE, .5)}}
.lv-thumb{position:absolute;right:0;top:45px;width:4px;border-radius:2px;background:${css(mix(LINE, TEXT, .18))}}
.lv-grip{width:${GRIP}px;display:flex;justify-content:center}
.lv-chat{width:${CHAT}px;background:${css(PANEL)};display:flex;flex-direction:column}
.lv-log{flex:1;padding:${PAD}px;display:flex;flex-direction:column;gap:14px;font-size:13px;overflow:hidden}
.lv-by{gap:6px;font-size:11px;font-weight:700}
.lv-rich{display:flex;flex-direction:column;gap:6px}.lv-rich code{background:none;padding:0;border:0;border-radius:0;font-size:inherit;font-family:Consolas,ui-monospace,Menlo,monospace;font-weight:700;color:${css(mix(VIOLET, TEXT, .45))}}
`;
  document.head.appendChild(style);

  // ----------------------------------------------------------- static parts
  const ib = (name, color = css(MUTED)) => `<div class="lv-ib">${ic(name, 16, color)}</div>`;
  const by = (icon, name, color) => `<div class="row lv-by" style="color:${css(color)}">${ic(icon, 13, css(color))}<span>${name}</span></div>`;
  const tab = (name, color, on) => `<div class="row lv-nav${on ? ' on' : ''}" style="padding:4px 9px;gap:7px;font-size:12px;border:1px solid ${on ? css(VIOLET, .45) : 'transparent'};color:${css(on ? TEXT : MUTED)}"><i style="width:8px;height:8px;border-radius:4px;background:${css(color)}"></i>${name}</div>`;
  const starter = t => `<div style="padding:4px 9px;font-size:12px;border-radius:8px;background:${css(CARD_HOVER)};border:1px solid ${css(LINE)}">${t}</div>`;
  const boards = REPOS.map((_, r) => {
    const lane = l => `<div class="lv-lane" data-l="${r}-${l}"><div class="row lv-head"><div class="lv-ring"><i></i></div><b class="grow">${LANES[l][0]}</b><span class="lv-count"></span></div><div class="hl"></div><div class="lv-cards"></div><div class="lv-thumb" hidden></div></div>`;
    return `<div class="lv-board" data-b="${r}"><div class="lv-lrow">${lane(0)}<div class="vl"></div>${lane(1)}</div><div class="hl"></div><div class="lv-lrow">${lane(2)}<div class="vl"></div>${lane(3)}</div></div>`;
  }).join('');
  root.innerHTML = `<div class="lv" aria-hidden="true">
<div class="lv-main">
  <div class="row lv-bar">${ib('panelLeft')}<b style="font-size:17px">Acme Store</b>
    <div class="row lv-seg"><div class="row lv-nav on">${ic('grid', 15, css(TEXT))}Boards</div><div class="row lv-nav">${ic('alert', 15, css(TEXT))}Plan &amp; issues</div></div>
    <div class="grow"></div>
    <div class="row lv-seg"><div class="row lv-chip on">${ic('grid', 15, css(VIOLET))}All repos</div>${REPOS.map(n => `<div class="row lv-chip">${ic('folder', 15, css(MUTED))}${n}</div>`).join('')}</div>
    ${ib('eye', css(VIOLET))}${ib('fit')}${ib('refresh')}${ib('settings')}${ib('panelRight')}</div>
  <div class="hl"></div>
  <div class="lv-body"><div class="lv-zoom"><div class="lv-boards">${boards}</div><canvas></canvas></div></div>
</div>
<div class="lv-grip"><div class="vl"></div></div>
<div class="lv-chat">
  <div class="row lv-bar" style="gap:10px"><div style="width:34px;height:34px;border-radius:10px;background:${css(CLAUDE, .12)};border:1px solid ${css(CLAUDE, .32)};display:grid;place-items:center">${ic('cpu', 17, css(CLAUDE))}</div>
    <div class="grow"><b style="font-size:15px;display:block;margin-bottom:3px">Orchestrator</b><div class="row" style="gap:7px;font-size:12px;color:${css(MUTED)}">claude:fable<span>·</span><i style="width:8px;height:8px;border-radius:4px;background:${css(GREEN)}"></i>ready</div></div></div>
  <div class="hl"></div>
  <div class="row" style="padding:8px 14px;gap:6px">${tab('Orchestrator', GREEN, true)}${tab('web', GREEN)}${tab('api', GREEN)}${tab('mobile', BLUE)}</div>
  <div class="hl"></div>
  <div class="lv-log">
    <div class="row"><div class="grow"></div><div style="max-width:420px;padding:8px 12px;border-radius:14px;background:${css(mix(CARD, VIOLET, .3))};border:1px solid ${css(VIOLET, .5)}">Add gift cards: buy one on the web, redeem it in the mobile app.</div></div>
    <div style="border-radius:10px;background:${css(BG)};border:1px solid ${css(LINE)}"><div class="row" style="padding:7px 10px;gap:8px;font-size:12px">${ic('check', 13, css(GREEN, .8))}<b style="color:${css(MUTED)}">3 steps</b><span class="grow cut mono" style="color:${css(MUTED, .7)}">Running gh issue list --label gift-cards</span>${ic('right', 13, css(MUTED))}</div></div>
    <div><div class="row" style="margin-bottom:4px">${by('cpu', 'Orchestrator', GREEN)}<div class="grow"></div><div style="padding:3px 6px">${ic('copy', 12, css(MUTED))}</div></div>
      <div class="lv-rich"><b>Plan</b><div style="height:2px"></div>
      <div class="row" style="gap:8px;align-items:flex-start"><span style="color:${css(VIOLET)}">•</span><span><b>api:</b> a gift-card model and two endpoints</span></div>
      <div class="row" style="gap:8px;align-items:flex-start"><span style="color:${css(VIOLET)}">•</span><span><b>web:</b> a purchase page at <code>/gift-cards</code></span></div>
      <div class="row" style="gap:8px;align-items:flex-start"><span style="color:${css(VIOLET)}">•</span><span><b>mobile:</b> a redeem screen</span></div>
      <div style="height:2px"></div><div>I have briefed all three leads. They are opening the GitHub issues now.</div></div></div>
    <div style="padding:11px;border-radius:12px;background:${css(mix(LANE, BLUE, .06))};border:1px solid ${css(BLUE, .28)}">${by('chat', 'lead:api reports', BLUE)}<div style="margin-top:6px">Gift-card endpoints are merged. Web and mobile can build on POST /gift-cards and POST /gift-cards/redeem.</div></div>
    <div><div class="row" style="margin-bottom:4px">${by('cpu', 'Orchestrator', GREEN)}<div class="grow"></div><div style="padding:3px 6px">${ic('copy', 12, css(MUTED))}</div></div>
      <div>API is done and merged. Web has one pull request ready for you to merge and one waiting on a design choice. Mobile is still building.</div></div>
  </div>
  <div class="hl"></div>
  <div style="padding:14px"><div class="row" style="gap:6px;margin-bottom:10px">${starter('What needs me?')}${starter('Status report')}${starter('Plan a feature')}</div>
    <div style="padding:9px;border-radius:14px;background:${css(BG)};border:1px solid ${css(LINE)}"><div style="padding:4px;color:${css(MUTED, .7)};margin-bottom:8px">Tell the orchestrator what to build…</div>
    <div class="row" style="gap:8px"><span class="grow" style="white-space:pre;font-size:11px;color:${css(MUTED, .6)}">Enter sends  ·  Shift+Enter: new line</span><div style="width:34px;height:34px;border-radius:8px;background:${css(VIOLET, .1225)};display:grid;place-items:center">${ic('send', 15, '#000')}</div></div></div></div>
</div></div>`;
  const lv = root.firstElementChild;
  const canvas = root.querySelector('canvas');
  const ctx = canvas.getContext('2d');
  const laneEls = {}, boardEls = [];
  root.querySelectorAll('.lv-lane').forEach(el => { laneEls[el.dataset.l] = { el, ring: el.querySelector('.lv-ring'), dot: el.querySelector('.lv-ring i'), title: el.querySelector('b'), count: el.querySelector('.lv-count'), head: el.querySelector('.lv-head'), list: el.querySelector('.lv-cards'), thumb: el.querySelector('.lv-thumb'), items: new Map(), hint: null }; });
  root.querySelectorAll('.lv-board').forEach(el => boardEls.push(el));

  // ------------------------------------------------------------- simulation
  let seed = 0x2F6E2B1;
  const roll = sides => { seed |= 0; seed = seed + 0x6D2B79F5 | 0; let t = Math.imul(seed ^ seed >>> 15, 1 | seed); t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) % Math.max(1, sides); };
  const DOING = ['Editing checkout.tsx', 'Running npm test', 'Reading the API client', 'Writing a migration', 'Fixing a type error', 'Pushing the branch', 'Searching the code', 'Writing tests', 'Running the linter', 'Reading the issue'];
  const VERBS = ['Add', 'Fix', 'Speed up', 'Refactor', 'Test', 'Redesign', 'Cache', 'Validate', 'Translate', 'Log'];
  const THINGS = ['gift card balance', 'checkout totals', 'the redeem endpoint', 'expiry reminders', 'the receipt email', 'refund to gift card', 'QR code scanner', 'the orders list', 'push notifications', 'the sign-in screen', 'currency rounding', 'the admin report'];
  const CROWD = 42;
  const slug = s => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
  let T = 0, ticks = 0, nextId = 4;
  const cards = [], ghosts = [], births = [], pulses = [];
  const now = () => Math.floor(T);
  [[0, 'Gift card purchase page', 'gift-card-purchase', 3, 'Mergeable', 326, 180, 'sonnet'],
   [0, 'Pick final card artwork layout', 'gift-card-artwork', 2, 'Input needed', 322, 2, 'haiku'],
   [0, 'Show balance in the header', 'header-balance', 0, 'Editing Header.tsx', 0, 14, 'haiku'],
   [0, 'Checkout accepts gift cards', 'checkout-gift-card', 1, '17/44 passed', 415, 18, 'sonnet'],
   [1, 'Rate-limit the redeem endpoint', 'redeem-rate-limit', 2, 'CI failing', 320, 11, 'haiku'],
   [1, 'Gift card expiry job', 'gift-card-expiry', 1, 'Awaiting review', 324, 60, 'haiku'],
   [2, 'Redeem screen', 'redeem-screen', 0, 'Running npm test', 0, 18, 'sonnet'],
   [2, 'Scan gift card QR code', 'scan-qr', 0, 'Reading Camera.kt', 0, 60, 'haiku'],
   [2, 'Balance widget', 'balance-widget', 2, 'Changes requested', 331, 22, 'haiku'],
  ].forEach(([repo, title, branch, column, label, pr, minutes, model]) => {
    const id = ++nextId; ++nextId;
    const part = /^(\d+)\/(\d+)/.exec(label);
    cards.push({ id, repo, title, branch, column, label, model, issue: pr ? pr - 100 : id + 200, updated: -minutes * 60, merged: false, ask: label === 'Input needed',
      pr: pr ? { number: pr, total: part ? +part[2] : 12, passed: part ? +part[1] : 12 } : null, moved: -99, born: -99 });
  });
  const move = (card, column, label) => {
    ghosts.push({ id: card.id, repo: card.repo, column: card.column, to: column, updated: card.updated, title: card.title, at: T });
    card.column = column; card.label = label; card.updated = now(); card.moved = T;
  };
  function tick() {
    ticks++;
    if (ticks % 12 === 0) {
      const working = cards.filter(c => c.column === 0);
      working.forEach((card, index) => { if (roll(Math.max(working.length, 3)) < 3 || index === roll(working.length)) card.label = DOING[roll(DOING.length)]; });
      for (const card of cards) if (card.column === 1 && card.pr && card.pr.passed < card.pr.total && card.label.endsWith('passed')) {
        card.pr.passed = Math.min(card.pr.total, card.pr.passed + 1 + roll(4)); card.label = `${card.pr.passed}/${card.pr.total} passed`;
      }
    }
    if (ticks % 20 === 0) pulses.push({ repo: roll(3), down: roll(2) === 0, at: T });
    if (ticks % 9 !== 0) return;
    const free = c => !c.merged && !c.ask;
    const active = cards.filter(c => !c.merged).length;
    const ready = cards.filter(c => c.column === 3 && free(c)).length;
    const pick = roll(12);
    let event = pick <= 2 ? (active >= CROWD ? 1 : 0) : pick <= 5 ? 1 : pick <= 7 ? 2 : pick === 8 ? 3 : pick === 9 ? 5 : ready === 0 ? 2 : 4;
    if (ready > 6) event = 4;
    const any = (column, age) => cards.filter(c => c.column === column && free(c) && now() >= c.updated + age && (column !== 1 || !c.pr || c.pr.passed >= c.pr.total))
      .sort((a, b) => a.updated - b.updated || a.id - b.id)[0];
    let card;
    if (event === 1) {
      if ((card = any(0, 9))) { const total = 12 + card.id % 5 * 8; card.pr = { number: card.id + 300, total, passed: 0 }; move(card, 1, `0/${total} passed`); }
    } else if (event === 2) {
      if ((card = any(1, 5))) { if (card.pr) card.pr.passed = card.pr.total; move(card, 3, 'Mergeable'); }
    } else if (event === 3) {
      if (cards.filter(c => c.column === 2 && free(c)).length < 6 && (card = any(1, 5))) move(card, 2, ['CI failing', 'Changes requested', 'Merge conflict'][card.id % 3]);
    } else if (event === 5) {
      if ((card = any(2, 7))) move(card, 0, 'Fixing it');
    } else if (event === 4) {
      if ((card = any(3, 4))) { move(card, 4, 'Merged'); card.merged = true; }
    } else {
      const repo = roll(3), title = `${VERBS[roll(VERBS.length)]} ${THINGS[roll(THINGS.length)]}`;
      const id = ++nextId; ++nextId;
      cards.push({ id, repo, title, branch: slug(title), column: 0, label: 'Setting up', model: roll(2) ? 'sonnet' : 'haiku', issue: id + 200, updated: now(), merged: false, ask: false, pr: null, moved: T, born: T });
      births.push({ repo, card: id, at: T });
    }
  }
  const prune = () => {
    for (let i = cards.length - 1; i >= 0; i--) if (cards[i].merged && T > cards[i].moved + 3) cards.splice(i, 1);
    const drop = (list, life) => { for (let i = list.length - 1; i >= 0; i--) if (T - list[i].at > life) list.splice(i, 1); };
    drop(ghosts, GHOST); drop(births, BIRTH); drop(pulses, PULSE);
  };
  // Start in the middle of a busy day, not on an empty board.
  for (let i = 0; i < 1500; i++) { T += TICK; tick(); prune(); }

  // ----------------------------------------------------- what a lane shows
  const reveal = c => c.born > -90 && T - c.born < BIRTH ? clamp((T - c.born - LAND) / 0.5) : 1;
  const arrive = c => clamp((T - c.moved - SHRINK - HOP) / ARRIVE);
  const opened = c => Math.min(reveal(c), arrive(c));
  const glow = c => Math.max(0, 1 - (T - c.moved) / GLOW) * reveal(c);
  const ghostHeight = g => { const close = clamp((T - g.at - (g.to === 4 ? 1.25 : SHRINK + 0.15)) / 0.45); return CARD_H * (1 - smooth(close)); };
  function laneItems(repo, lane) {
    const all = [];
    for (const c of cards) if (c.repo === repo && c.column === lane && reveal(c) > 0) all.push({ key: 'c' + c.id, id: c.id, updated: c.updated, card: c, h: opened(c) * CARD_H });
    for (const g of ghosts) if (g.repo === repo && g.column === lane) all.push({ key: 'g' + g.id + '.' + lane, id: g.id, updated: g.updated, ghost: g, h: ghostHeight(g) });
    return all.sort((a, b) => b.updated - a.updated || b.id - a.id);
  }
  // Where a card sits, measured from the top-left corner of the map.
  function slotOf(items, repo, lane, id) {
    let index = 0;
    if (id != null) { index = items.findIndex(i => i.id === id); if (index < 0) return null; }
    let above = 0;
    for (let i = 0; i < index; i++) above += items[i].h + 10;
    const top = MAP_H + 1 + (lane >> 1) * (LANE_H + 1), y = top + 45 + 12 + above;
    if (y + CARD_H / 2 < top + 45 || y + CARD_H / 2 > top + LANE_H) return null;
    return { x: repo * (BOARD + GAP) + 1 + (lane & 1) * (LANE_W + 1) + 12, y, w: LANE_W - 24, h: CARD_H };
  }

  // ------------------------------------------------------------------ cards
  function cardHtml(c) {
    const accent = LANES[c.column][1], col = css(accent), muted = css(MUTED);
    if (c.ask) {
      const ans = (t, tint) => `<span class="lv-ans" style="color:${css(tint)};background:${css(tint, .14)};border-color:${css(tint, .5)}">${t}</span>`;
      return `<div class="lv-top" style="gap:8px"><div class="row" style="height:18px;overflow:hidden;gap:8px;align-items:flex-start;flex:none">${ic('alert', 15, css(ORANGE))}<b class="grow" style="font-size:13px">${esc(c.title)}</b></div>
<div style="height:34px;overflow:hidden;font-size:12px;color:${css(ORANGE)}">Two layouts fit the design. May I use the wide one and delete the old image files?</div></div>
<div class="lv-div" style="background:${css(mix(TASK_LINE, RED, .35))}"></div><div class="row lv-foot" style="gap:6px">${ans('Allow', GREEN)}${ans('Deny', RED)}<div class="grow"></div><span class="lv-tool">${ic('open', 13, css(BLUE))}</span><span class="lv-tool">${ic('chat', 13, css(BLUE))}</span></div>`;
    }
    const ready = c.column === 3, reviewing = ready && LEAD_BUSY[c.repo];
    const label = reviewing ? 'Lead is reviewing' : ready ? '' : c.label;
    let foot = (c.column < 2 || reviewing ? spin(col) : '') + `<span class="grow cut" style="color:${col}">${esc(label)}</span><div class="row" style="gap:8px">`;
    if (c.pr) foot += `<div class="row lv-num">${ic('pr', 13, col)}<b>#${c.pr.number}</b></div>`;
    foot += `<div class="row lv-num" style="color:${muted}">${ic('alert', 13, muted)}#${c.issue}</div></div>`;
    if (ready && c.pr) foot += reviewing
      ? `<div class="row lv-merge" style="background:${css(CARD_HOVER)};border-color:${css(LINE)}">${ic('merge', 13, muted)}Merge</div>`
      : `<div class="row lv-merge" style="background:${css(GREEN)};color:${css(rgb(.03, .05, .08))}">${ic('merge', 13, '#000')}Merge</div>`;
    return `<div class="lv-top"><div class="lv-ttl"><div class="lv-ava">${ic('cpu', 15, css(CLAUDE))}</div><b>${esc(c.title)}</b></div>
<div class="row lv-br"><div class="row grow cut">${ic('branch', 13, muted)}<span>${esc(c.branch)}</span></div><span class="lv-tag">claude:${c.model}</span></div></div>
<div class="lv-div"${c.column === 2 ? ` style="background:${css(mix(TASK_LINE, RED, .35))}"` : ''}></div><div class="row lv-foot">${foot}</div>`;
  }
  function paintLane(repo, lane, items) {
    const L = laneEls[repo + '-' + lane], tint = LANES[lane][1];
    const lit = Math.max(0, ...births.filter(b => b.repo === repo).map(b => { const t = T - b.at; return t < LAND - 0.25 ? 0 : t < LAND ? (t - (LAND - 0.25)) / 0.25 : Math.max(0, 1 - (t - LAND) / 0.9); }));
    const flash = Math.max(lane === 0 ? lit : 0, ...ghosts.filter(g => g.repo === repo && g.to === lane).map(g => 1 - Math.min(1, (T - g.at) / GHOST)));
    const state = flash.toFixed(2);
    if (L.flash !== state) {
      L.flash = state;
      L.head.style.background = css(mix(PANEL, tint, 0.09 + 0.16 * flash));
      L.ring.style.background = css(tint, 0.16 + 0.3 * flash); L.ring.style.borderColor = css(tint, 0.45);
      L.dot.style.background = css(mix(tint, WHITE, flash)); L.title.style.color = css(mix(TEXT, tint, flash));
      L.count.style.cssText = `color:${css(mix(TEXT, tint, 0.5 + 0.5 * flash))};background:${css(tint, 0.10 + 0.22 * flash)};border-color:${css(tint, 0.25 + 0.6 * flash)}`;
    }
    const count = String(items.filter(i => i.card).length);
    if (L.count.textContent !== count) L.count.textContent = count;
    if (!items.length !== !!L.hint) {
      if (L.hint) { L.hint.remove(); L.hint = null; } else { L.hint = document.createElement('div'); L.hint.className = 'lv-hint cut'; L.hint.textContent = LANES[lane][2]; L.list.prepend(L.hint); }
    }
    const seen = new Set();
    let before = L.hint ? L.hint.nextSibling : L.list.firstChild, total = 24;
    for (const item of items) {
      seen.add(item.key); total += item.h + 10;
      let it = L.items.get(item.key);
      if (!it) { it = { el: document.createElement('div') }; it.el.className = 'lv-cw'; it.el.innerHTML = item.card ? '<div class="lv-card"></div>' : '<div style="height:100%"><div class="cut" style="height:100%;border:1px solid;font-weight:700"></div></div>'; it.face = it.el.firstChild; L.items.set(item.key, it); }
      if (it.el !== before) L.list.insertBefore(it.el, before); else before = before.nextSibling;
      const h = item.h.toFixed(1);
      if (it.h !== h) { it.h = h; it.el.style.height = h + 'px'; }
      if (item.card) {
        const c = item.card, key = c.column + c.label + (c.pr ? c.pr.number : '');
        if (it.key !== key) { it.key = key; it.face.innerHTML = cardHtml(c); }
        const accent = LANES[c.column][1], alert = c.column === 2;
        const g = glow(c), pulse = c.column === 0 ? Math.sin(T * 2.2 + c.id) * 0.5 + 0.5 : 0;
        const look = g.toFixed(2) + pulse.toFixed(2);
        if (it.look !== look) {
          it.look = look;
          const fill = mix(alert ? mix(TASK, RED, 0.13) : TASK, accent, 0.14 * g);
          const edge = mix(alert ? mix(TASK_LINE, RED, 0.55) : TASK_LINE, accent, Math.max(g, 0.45 * pulse));
          const s = it.face.style;
          s.background = css(fill); s.borderColor = css(edge);
          s.boxShadow = `0 0 ${(8 + 22 * Math.max(g, 0.5 * pulse)).toFixed(1)}px ${css(accent, 0.5 * g + 0.18 * pulse)}${g > 0.01 ? `,inset 0 0 0 ${g.toFixed(2)}px ${css(edge)}` : ''}`;
        }
      } else {
        // A card that left: it shrinks into a spark right where it was.
        const gh = item.ghost, t = T - gh.at, shipped = gh.to === 4;
        const k = shipped ? 0 : smooth(Math.min(1, t / SHRINK)), fade = shipped || t >= SHRINK ? 0 : 1;
        const tone = shipped ? GREEN : tint, wide = LANE_W - 24;
        it.face.style.padding = `${Math.max(0, (item.h / 2 - 6) * k).toFixed(1)}px ${Math.max(0, (wide / 2 - 6) * k).toFixed(1)}px`;
        const s = it.face.firstChild.style;
        s.padding = (12 * (1 - k)).toFixed(1) + 'px'; s.borderRadius = (12 - 6 * k).toFixed(1) + 'px';
        s.background = css(mix(TASK, mix(tone, WHITE, 0.5), k), fade); s.borderColor = css(tone, fade);
        s.color = css(TEXT, fade * Math.max(0, 1 - k * 2.5));
        if (!it.key) { it.key = 1; it.face.firstChild.textContent = gh.title; }
      }
    }
    for (const [key, it] of L.items) if (!seen.has(key)) { it.el.remove(); L.items.delete(key); }
    const room = LANE_H - 45;
    if (total > room + 1) { L.thumb.hidden = false; L.thumb.style.height = (room * room / total).toFixed(0) + 'px'; } else L.thumb.hidden = true;
    return lit;
  }

  // ------------------------------------------------------------------- map
  const TAU = Math.PI * 2;
  const disc = (x, y, r, color, a = 1) => { if (r <= 0 || a <= 0) return; ctx.fillStyle = css(color, a); ctx.beginPath(); ctx.arc(x, y, r, 0, TAU); ctx.fill(); };
  const ring = (x, y, r, color, a, width) => { if (r <= 0 || a <= 0) return; ctx.strokeStyle = css(color, a); ctx.lineWidth = width; ctx.beginPath(); ctx.arc(x, y, r, 0, TAU); ctx.stroke(); };
  const bez = (p, t) => { const u = 1 - t, a = u * u * u, b = 3 * u * u * t, c = 3 * u * t * t, d = t * t * t; return [a * p[0][0] + b * p[1][0] + c * p[2][0] + d * p[3][0], a * p[0][1] + b * p[1][1] + c * p[2][1] + d * p[3][1]]; };
  const spent = (p, leave) => p < leave ? 1 : p < leave + 0.08 ? 1 - (p - leave) / 0.08 : p < 0.78 ? 0 : ((p - 0.78) / 0.22) * (1 + 0.6 * (1 - (p - 0.78) / 0.22));
  const FONT = '"Segoe UI",system-ui,-apple-system,"Helvetica Neue",Arial,sans-serif', MONO = 'Consolas,ui-monospace,"SF Mono",Menlo,monospace';
  function drawNode(node, x, y, radius, chief, born) {
    const busy = node.mood === 'busy';
    const accent = busy ? BLUE : chief ? VIOLET : GREEN;
    const orbit = radius + (chief ? 11 : 9), turn = T * (busy ? 2.6 : 0.5);
    ring(x, y, orbit, TEXT, 0.08, 1);
    const sweep = busy ? 2.4 : 1.3;
    ctx.lineWidth = 2;
    for (let i = 0; i < 18; i++) {
      const k = i / 18, from = turn + k * sweep;
      ctx.strokeStyle = css(accent, k * k * 0.9); ctx.beginPath(); ctx.arc(x, y, orbit, from, from + sweep / 18 + 0.02); ctx.stroke();
    }
    const count = chief ? 6 : clamp(node.moons.length, 4, 12);
    for (let place = 0; place < count; place++) {
      const color = chief ? mix(accent, WHITE, 0.35) : node.moons[place] || mix(BG, accent, 0.55);
      const p = chief ? born[place] : born[count - 1 - place];
      const size = p == null ? 1 : spent(p, chief ? 0 : 0.3);
      if (size <= 0.01) continue;
      const angle = -turn * 0.3 + place / count * TAU, dx = x + Math.cos(angle) * orbit, dy = y + Math.sin(angle) * orbit;
      disc(dx, dy, 4.6 * size, BG); disc(dx, dy, 2.9 * size, color, Math.min(1, size));
    }
    const r = radius * 0.94;
    if (node.selected) ring(x, y, r + 4, accent, 0.8, 1.5);
    disc(x, y + 3, r, BLACK, 0.4); disc(x, y, r, BG);
    if (chief) {
      disc(x, y, r, mix(BG, accent, 0.14)); ring(x, y, r - 1, accent, 1, 2);
      const k = r * 1.12 / 164, at = (px, py) => [x + (px - 128) * k, y + (py - 128) * k], ink = '#8B7CF6';
      ctx.strokeStyle = ink; ctx.lineWidth = 24 * k; ctx.lineCap = 'round'; ctx.beginPath();
      let c = at(128, 88); ctx.arc(c[0], c[1], 40 * k, -Math.PI / 6, -Math.PI * 1.5, true);
      c = at(128, 168); ctx.arc(c[0], c[1], 40 * k, -Math.PI / 2, Math.PI * 5 / 6);
      ctx.stroke(); ctx.lineCap = 'butt';
      ctx.fillStyle = ink;
      for (const [px, py] of [[162.64, 68], [93.36, 188]]) { c = at(px, py); ctx.beginPath(); ctx.arc(c[0], c[1], 22 * k, 0, TAU); ctx.fill(); }
    } else {
      const shades = busy ? [rgb(0.35, 0.85, 1), BLUE, VIOLET] : [rgb(0.62, 0.93, 0.42), GREEN, rgb(0.16, 0.74, 0.78)];
      const a = T * (busy ? 1.5 : 0.4), rx = Math.cos(a) * r, ry = Math.sin(a) * r;
      const fill = ctx.createLinearGradient(x - rx, y - ry, x + rx, y + ry);
      shades.forEach((shade, i) => fill.addColorStop(i / 2, css(shade)));
      ctx.fillStyle = fill; ctx.beginPath(); ctx.arc(x, y, r, 0, TAU); ctx.fill();
      for (let i = 0; i < 7; i++) { const k = 1 - i / 7; ring(x, y, r - 0.6 - i * 1.1, BLACK, 0.2 * k * k, 1.3); }
      disc(x - r * 0.3, y - r * 0.36, r * 0.42, WHITE, 0.13); disc(x - r * 0.3, y - r * 0.36, r * 0.2, WHITE, 0.16);
      ring(x, y, r, WHITE, 0.3, 1);
      ctx.fillStyle = css(WHITE, 0.96); ctx.font = `700 16px ${FONT}`; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText(node.title[0].toUpperCase(), x, y + 0.5);
    }
    const left = x + orbit + (chief ? 20 : 16), size = chief ? 17 : 14, top = y - (size + 22) / 2;
    ctx.textAlign = 'left'; ctx.textBaseline = 'top';
    ctx.fillStyle = css(TEXT); ctx.font = `700 ${size}px ${FONT}`; ctx.fillText(node.title, left, top + size * 0.12);
    const tone = busy ? BLUE : GREEN, row = top + size + 9, beat = busy ? Math.sin(T * 5) * 0.5 + 0.5 : 0;
    disc(left + 4, row + 7, 3.2 + 2.5 * beat, tone, 0.25); disc(left + 4, row + 7, 3.2, tone);
    ctx.font = `12px ${MONO}`; ctx.fillStyle = css(mix(tone, TEXT, 0.25)); ctx.fillText(node.state, left + 14, row + 1.5);
    ctx.fillStyle = css(MUTED); ctx.fillText(' / ' + node.info, left + 14 + ctx.measureText(node.state).width, row + 1.5);
  }
  function drawBirth(p, chief, lead, curve) {
    const part = (from, to) => clamp((p * 2.5 - from) / (to - from)), bright = mix(VIOLET, WHITE, 0.45);
    const send = part(0, 0.42);
    if (send < 1) ring(chief[0], chief[1], CHIEF_R + 4 + 22 * send, VIOLET, 0.8 * (1 - send), 2);
    const run = part(0.03, 0.7);
    if (run > 0 && run < 1) {
      const t = smooth(run);
      for (let tail = 8; tail >= 0; tail--) { const at = t - tail * 0.035; if (at < 0) continue; const f = 1 - tail / 9, d = bez(curve, at); disc(d[0], d[1], 1.5 + 4.5 * f, VIOLET, f * f * 0.9); }
      const head = bez(curve, t); disc(head[0], head[1], 13, VIOLET, 0.22); disc(head[0], head[1], 4, bright);
    }
    const burst = part(0.64, 1.15);
    if (burst > 0 && burst < 1) {
      const out = 1 - (1 - burst) ** 2;
      ring(lead[0], lead[1], LEAD_R + 3 + 26 * out, VIOLET, 0.9 * (1 - burst), 2.5); ring(lead[0], lead[1], LEAD_R + 3 + 13 * out, VIOLET, 0.5 * (1 - burst), 1.5);
      for (let i = 0; i < 10; i++) { const a = i / 10 * TAU + 0.3, reach = LEAD_R + 6 + 30 * out; disc(lead[0] + Math.cos(a) * reach, lead[1] + Math.sin(a) * reach, 2.4 * (1 - burst) + 0.6, bright, 1 - burst); }
    }
  }
  function drawMap() {
    const cx = WIDTH / 2, center = [cx, CHIEF_Y], from = [cx, CHIEF_Y + CHIEF_R];
    const all = births.map(b => Math.min(1, (T - b.at) / BIRTH));
    const leads = REPOS.map((title, i) => {
      const mine = cards.filter(c => c.repo === i && !c.merged);
      return { title, mood: LEAD_BUSY[i] ? 'busy' : 'idle', state: LEAD_BUSY[i] ? 'working' : 'idle', info: `${mine.length} ${mine.length === 1 ? 'task' : 'tasks'}`, moons: mine.map(c => LANES[c.column][1]), x: leadX(i),
        born: births.filter(b => b.repo === i).map(b => Math.min(1, (T - b.at) / BIRTH)) };
    });
    leads.forEach((lead, i) => {
      const to = [lead.x, LEAD_Y - LEAD_R], curve = [from, [from[0], from[1] + 46], [to[0], to[1] - 48], to];
      ctx.strokeStyle = css(LINE); ctx.lineWidth = 2;
      ctx.beginPath(); ctx.moveTo(...from); ctx.bezierCurveTo(...curve[1], ...curve[2], ...to); ctx.stroke();
      ctx.beginPath(); ctx.moveTo(lead.x, LEAD_Y + LEAD_R); ctx.lineTo(lead.x, MAP_H); ctx.stroke();
      disc(lead.x, MAP_H, 5, LINE); disc(lead.x, MAP_H, 2.5, mix(LINE, VIOLET, 0.6));
      let pulse = null;
      for (const p of pulses) if (p.repo === i) pulse = p;
      if (pulse) {
        const raw = Math.min(1, (T - pulse.at) / PULSE), down = pulse.down, t = down ? raw : 1 - raw, gone = raw;
        const color = down ? BLUE : GREEN, lead_at = [lead.x, LEAD_Y];
        if (gone < 0.25) { const k = gone / 0.25, at = down ? center : lead_at; ring(at[0], at[1], (down ? CHIEF_R : LEAD_R) + 5 + 12 * k, color, 0.7 * (1 - k), 2); }
        ctx.strokeStyle = css(color, 0.55); ctx.lineWidth = 3; ctx.lineCap = 'round'; ctx.beginPath();
        for (let step = 0; step <= 12; step++) { const d = bez(curve, clamp(down ? t - step * 0.02 : t + step * 0.02)); step ? ctx.lineTo(...d) : ctx.moveTo(...d); }
        ctx.stroke(); ctx.lineCap = 'butt';
        const head = bez(curve, t);
        disc(head[0], head[1], 16, color, 0.10); disc(head[0], head[1], 10, color, 0.25); disc(head[0], head[1], 5, mix(color, WHITE, 0.6)); disc(head[0], head[1], 2.2, WHITE);
        if (gone > 0.8) { const k = (gone - 0.8) / 0.2, at = down ? lead_at : center, r = down ? LEAD_R : CHIEF_R; disc(at[0], at[1], r + 10, color, 0.18 * k); ring(at[0], at[1], r + 4 + 16 * k, color, 0.9 * (1 - k * 0.6), 2.5); }
      }
      for (const p of lead.born) drawBirth(p, center, [lead.x, LEAD_Y], curve);
    });
    drawNode({ title: 'Orchestrator', mood: 'idle', state: 'idle', info: 'claude:fable', selected: true }, cx, CHIEF_Y, CHIEF_R, true, all);
    leads.forEach(lead => drawNode(lead, lead.x, LEAD_Y, LEAD_R, false, lead.born));
  }

  // ---------------------------------------------------------------- sparks
  const roundRect = (x, y, w, h, r) => { r = Math.min(r, w / 2, h / 2); ctx.beginPath(); ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r); ctx.arcTo(x + w, y + h, x, y + h, r); ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath(); };
  function drawSpark(s) {
    const slot = s.slot, color = s.color, bright = mix(color, WHITE, 0.55), target = [slot.x + slot.w / 2, slot.y + 6];
    const place = u => {
      u = clamp(u);
      if (s.plug) return u < 0.35 ? [s.from[0] + (s.plug[0] - s.from[0]) * u / 0.35, s.from[1] + (s.plug[1] - s.from[1]) * u / 0.35]
        : bez([s.plug, [s.plug[0], s.plug[1] + 40], [target[0], target[1] - 44], target], (u - 0.35) / 0.65);
      return bez([s.from, [s.from[0], s.from[1] - 54], [target[0], target[1] - 70], target], u);
    };
    if (s.fly > 0 && s.open <= 0) {
      const at = s.fly * (0.35 + 0.65 * s.fly);
      for (let tail = 13; tail >= 1; tail--) { const behind = at - tail * 0.022; if (behind < 0) continue; const f = 1 - tail / 14, d = place(behind); disc(d[0], d[1], 1.2 + 4.6 * f, color, f * f * 0.85); }
      const head = place(at);
      disc(head[0], head[1], 20, color, 0.10); disc(head[0], head[1], 12, color, 0.22); disc(head[0], head[1], 5.5, bright); disc(head[0], head[1], 2.5, WHITE);
    }
    if (s.open > 0 && s.open < 1) {
      const open = s.open, left = 1 - open, wide = 1 - (1 - Math.min(1, open / 0.3)) ** 3;
      const half = Math.max(4, slot.w / 2 * wide), depth = Math.max(5, open * slot.h);
      roundRect(target[0] - half, slot.y, half * 2, depth, 12);
      ctx.fillStyle = css(color, 0.16 * left); ctx.fill(); ctx.strokeStyle = css(bright, left); ctx.lineWidth = 1 + 2 * left; ctx.stroke();
      ctx.strokeStyle = css(WHITE, left * left); ctx.lineWidth = 2.5; ctx.lineCap = 'round'; ctx.beginPath(); ctx.moveTo(target[0] - half + 8, slot.y + depth); ctx.lineTo(target[0] + half - 8, slot.y + depth); ctx.stroke(); ctx.lineCap = 'butt';
      disc(target[0], target[1], 5.5 * (1 - wide) + 0.1, WHITE, 1 - wide);
      const out = 1 - left ** 3;
      for (let bit = 0; bit < 14; bit++) { const a = bit / 14 * TAU + 0.4, reach = 8 + (40 + 26 * (bit % 3)) * out; disc(target[0] + Math.cos(a) * reach * 1.6, target[1] + 10 + Math.sin(a) * reach * 0.7, 2.6 * left + 0.4, bright, left); }
      ring(target[0], target[1], 8 + 60 * out, color, 0.5 * left * left, 2);
    }
  }
  function trail(points, length) {
    ctx.beginPath(); ctx.moveTo(...points[0]);
    for (let i = 1; i < points.length; i++) {
      const a = points[i - 1], b = points[i], step = Math.hypot(b[0] - a[0], b[1] - a[1]);
      if (step >= length) { const k = step > 0 ? length / step : 0; ctx.lineTo(a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k); return; }
      ctx.lineTo(...b); length -= step;
    }
  }
  function halfOutline(slot, side) {
    const r = 12, mid = slot.x + slot.w / 2, edge = mid + side * slot.w / 2, top = slot.y, bottom = slot.y + slot.h, points = [[mid, top], [edge - side * r, top]];
    for (let i = 1; i <= 6; i++) { const a = i / 6 * Math.PI / 2; points.push([edge - side * r + side * r * Math.sin(a), top + r - r * Math.cos(a)]); }
    points.push([edge, bottom - r]);
    for (let i = 1; i <= 6; i++) { const a = i / 6 * Math.PI / 2; points.push([edge - side * r + side * r * Math.cos(a), bottom - r + r * Math.sin(a)]); }
    points.push([mid, bottom]);
    return points;
  }
  function drawCheer(slot, t, lead) {
    if (t <= 0 || t >= 1) return;
    const part = (from, to) => clamp((t - from) / (to - from)), ease = k => 1 - (1 - k) ** 3;
    const cx = slot.x + slot.w / 2, cy = slot.y + slot.h / 2, bright = mix(GREEN, WHITE, 0.45);
    const leave = part(0.7, 1), seen = Math.max(0, 1 - leave * 2.2), around = ease(part(0, 0.3));
    roundRect(slot.x, slot.y, slot.w, slot.h, 12); ctx.fillStyle = css(mix(BG, GREEN, 0.16), 0.92 * around * seen); ctx.fill();
    ctx.lineCap = 'round'; ctx.lineJoin = 'round';
    for (const side of [1, -1]) {
      const points = halfOutline(slot, side), reach = (slot.w + slot.h) * around;
      trail(points, reach); ctx.strokeStyle = css(GREEN, 0.25 * seen); ctx.lineWidth = 6; ctx.stroke();
      trail(points, reach); ctx.strokeStyle = css(bright, seen); ctx.lineWidth = 2; ctx.stroke();
    }
    const circle = ease(part(0.16, 0.46));
    if (circle > 0 && seen > 0) { disc(cx, cy, 30, GREEN, 0.10 * circle * seen); ctx.strokeStyle = css(bright, seen); ctx.lineWidth = 3; ctx.beginPath(); ctx.arc(cx, cy, 22, -Math.PI / 2, -Math.PI / 2 + circle * TAU); ctx.stroke(); }
    const mark = ease(part(0.4, 0.6));
    if (mark > 0 && seen > 0) { trail([[cx - 9.5, cy + 0.5], [cx - 3, cy + 7.5], [cx + 10.5, cy - 7]], 30 * mark); ctx.strokeStyle = css(WHITE, seen); ctx.lineWidth = 3.5; ctx.stroke(); }
    ctx.lineCap = 'butt'; ctx.lineJoin = 'miter';
    const twinkle = part(0.5, 0.78);
    if (twinkle > 0 && twinkle < 1) {
      const size = Math.sin(twinkle * Math.PI);
      for (const [dx, dy, big] of [[-0.34, -0.26, 6], [0.36, -0.2, 4.5], [0.3, 0.28, 5.5], [-0.3, 0.26, 4]]) {
        const x = cx + dx * slot.w, y = cy + dy * slot.h, arm = big * size;
        ctx.beginPath(); ctx.moveTo(x, y - arm); ctx.quadraticCurveTo(x, y, x + arm, y); ctx.quadraticCurveTo(x, y, x, y + arm); ctx.quadraticCurveTo(x, y, x - arm, y); ctx.quadraticCurveTo(x, y, x, y - arm);
        ctx.fillStyle = css(bright, size); ctx.fill();
      }
    }
    if (leave > 0) {
      const curve = [[cx, cy], [cx, cy - 90], [lead[0], lead[1] + 120], lead], at = smooth(leave);
      for (let tail = 13; tail >= 1; tail--) { const behind = at - tail * 0.02; if (behind < 0) continue; const f = 1 - tail / 14, d = bez(curve, behind); disc(d[0], d[1], 1.2 + 4.4 * f, GREEN, f * f * 0.85); }
      const head = bez(curve, at);
      disc(head[0], head[1], 18, GREEN, 0.12); disc(head[0], head[1], 11, GREEN, 0.25); disc(head[0], head[1], 5, bright); disc(head[0], head[1], 2.3, WHITE);
      const arrived = part(0.9, 1);
      if (arrived > 0) ring(lead[0], lead[1], LEAD_R + 6 + 18 * arrived, GREEN, 0.9 * (1 - arrived * 0.5), 2.5);
    }
  }

  // ------------------------------------------------------------------ frame
  let scale = 1, pixels = 0;
  function resize() {
    // A phone is too narrow for the whole window. It gets a close look at
    // the orchestrator and the middle team instead, big enough to read.
    const phone = root.clientWidth < 640, wide = phone ? 392 : W, tall = phone ? 560 : H;
    const left = phone ? PAD + WIDTH / 2 * ZOOM - wide / 2 : 0;
    root.style.aspectRatio = `${wide}/${tall}`;
    scale = root.clientWidth / wide;
    lv.style.transform = `scale(${scale}) translate(${-left}px,0)`;
    const k = ZOOM * scale * Math.min(phone ? 2 : 3, window.devicePixelRatio || 1);
    if (k !== pixels) { pixels = k; canvas.width = Math.ceil(WIDTH * k); canvas.height = Math.ceil(FULL_H * k); }
  }
  function frame() {
    const items = {};
    for (let repo = 0; repo < 3; repo++) {
      let lit = 0;
      for (let lane = 0; lane < 4; lane++) { const list = items[repo + '-' + lane] = laneItems(repo, lane); lit = Math.max(lit, paintLane(repo, lane, list)); }
      const state = lit.toFixed(2), el = boardEls[repo];
      if (el.lit !== state) { el.lit = state; el.style.borderColor = css(mix(LINE, VIOLET, lit)); el.style.boxShadow = lit > 0.01 ? `0 0 ${(30 * lit).toFixed(1)}px ${css(VIOLET, 0.5 * lit)},inset 0 0 0 ${lit.toFixed(2)}px ${css(mix(LINE, VIOLET, lit))}` : 'none'; }
    }
    ctx.setTransform(pixels, 0, 0, pixels, 0, 0);
    ctx.clearRect(0, 0, WIDTH, FULL_H);
    drawMap();
    for (const b of births) {
      const slot = slotOf(items[b.repo + '-0'], b.repo, 0, null), t = T - b.at, x = leadX(b.repo);
      if (slot) drawSpark({ from: [x, LEAD_Y + LEAD_R], plug: [x, MAP_H], slot, fly: clamp((t - DIVE) / (LAND - DIVE)), open: clamp((t - LAND) / 0.5), color: VIOLET });
    }
    for (const g of ghosts) {
      const t = T - g.at, start = slotOf(items[g.repo + '-' + g.column], g.repo, g.column, g.id);
      if (!start) continue;
      if (g.to === 4) { drawCheer(start, Math.min(1, t / 1.6), [leadX(g.repo), LEAD_Y]); continue; }
      const slot = slotOf(items[g.repo + '-' + g.to], g.repo, g.to, g.id);
      if (slot) drawSpark({ from: [start.x + start.w / 2, start.y + CARD_H / 2], plug: null, slot, fly: clamp((t - SHRINK) / HOP), open: clamp((t - SHRINK - HOP) / ARRIVE), color: LANES[g.to][1] });
    }
  }
  let last = 0, owed = 0, visible = true, running = false;
  function loop(time) {
    running = false;
    if (!visible || document.hidden) return;
    const dt = Math.min(0.1, last ? (time - last) / 1000 : 0);
    last = time; T += dt; owed += dt;
    while (owed >= TICK) { owed -= TICK; tick(); }
    prune(); frame(); wake();
  }
  const wake = () => { if (!running) { running = true; requestAnimationFrame(loop); } };
  const rest = () => { last = 0; wake(); };
  new ResizeObserver(() => { resize(); frame(); }).observe(root);
  new IntersectionObserver(entries => { visible = entries[0].isIntersecting; rest(); }).observe(root);
  document.addEventListener('visibilitychange', rest);
  resize(); frame(); wake();
  // For a still picture: ?still stops the motion after the first frame.
  if (/[?&]still/.test(location.search)) visible = false;
})();
