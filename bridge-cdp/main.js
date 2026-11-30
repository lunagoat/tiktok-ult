#!/usr/bin/env node
// ttu-bridge (real-browser engine): drives an installed Chromium-family
// browser (Helium, Chromium, Chrome, ...) through the DevTools protocol, with
// its own profile. Same JSON-lines protocol as the other bridges.
//
// Design rule: leave NO footprint in the page. TikTok stops applying likes,
// favourites and follows for a browser profile whose pages look instrumented
// or automated, and keeps distrusting it afterwards. So this bridge
//   - injects nothing (no init script, no wrapped fetch/XHR, no bindings),
//   - learns request parameters from DevTools network events (outside the page),
//   - only ever asks the page to run its own, untouched `fetch`,
//   - uses a fixed debugging port (an auto-chosen port 0 makes the browser
//     report navigator.webdriver = true) and does not enable the Runtime domain.
//
// Hidden mode runs the browser with no window (--ozone-platform=headless: the
// full browser, not "headless mode"). One profile can only be open in one
// browser process, so "show" restarts it as an ordinary visible window with
// no DevTools at all, and closing that window restarts the hidden one.
'use strict';
const { spawn } = require('child_process');
const fs = require('fs');
const net = require('net');
const os = require('os');
const path = require('path');
const readline = require('readline');

const HOME = 'https://www.tiktok.com/foryou';
const dataDir = process.env.TTU_PROFILE || path.join(
  process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share'), 'tiktok-ult', 'browser');
fs.mkdirSync(dataDir, { recursive: true });

const emit = (o) => process.stdout.write('@ttu ' + JSON.stringify(o) + '\n');
const log = (...a) => process.stderr.write('ttu-bridge: ' + a.join(' ') + '\n');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function findBrowser() {
  if (process.env.TTU_BROWSER) return process.env.TTU_BROWSER;
  const names = ['helium-browser', 'helium', 'chromium', 'google-chrome-stable', 'google-chrome',
    'brave', 'brave-browser', 'vivaldi', 'vivaldi-stable', 'microsoft-edge-stable'];
  for (const dir of (process.env.PATH || '').split(':')) {
    for (const n of names) {
      const p = path.join(dir, n);
      try { fs.accessSync(p, fs.constants.X_OK); return p; } catch (e) {}
    }
  }
  return null;
}

const freePort = () => new Promise((resolve, reject) => {
  const s = net.createServer();
  s.on('error', reject);
  s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)); });
});

// ---------------------------------------------------------------- state

let child = null;      // browser process
let ws = null;         // DevTools connection (hidden mode only)
let session = null;    // attached page session id
let visible = false;
let nextId = 1;
const pending = new Map();
let quitting = false;
let generation = 0;
let pauseTimer = null;

// Learned from the page's own requests, seen through DevTools. Volatile or
// endpoint-sensitive fields (screen dimensions, login flags, device_platform)
// are always read live or chosen per endpoint in callScript.
const COMMON_KEYS = [
  'WebIdLastTime', 'aid', 'app_language', 'app_name', 'browser_language', 'browser_name',
  'browser_online', 'browser_platform', 'browser_version', 'channel', 'cookie_enabled',
  'device_id', 'language', 'odinId', 'os', 'priority_region', 'referer', 'region',
  'tz_name', 'webcast_language',
];
let learned = {};
let learnedCsrf = '';

function learn(urlStr, headers) {
  try {
    const u = new URL(urlStr);
    if (!/(^|\.)tiktok\.com$/.test(u.hostname)) return;
    const t = headers && (headers['tt-csrf-token'] || headers['Tt-Csrf-Token']);
    if (t) learnedCsrf = t;
    if (u.searchParams.get('aid') !== '1988' || !u.searchParams.get('device_id')) return;
    for (const k of COMMON_KEYS) {
      const v = u.searchParams.get(k);
      if (v !== null) learned[k] = v;
    }
  } catch (e) {}
}

function cdp(method, params = {}, sess = session) {
  return new Promise((resolve, reject) => {
    if (!ws || ws.readyState !== 1) return reject(new Error('not connected'));
    const id = nextId++;
    pending.set(id, { resolve, reject });
    const msg = { id, method, params };
    if (sess) msg.sessionId = sess;
    ws.send(JSON.stringify(msg));
  });
}

/// Evaluate an expression in the page and return its (awaited) value.
async function pageEval(expression, timeoutMs = 30000, sess = session) {
  const r = await Promise.race([
    cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sess),
    sleep(timeoutMs).then(() => { throw new Error('timed out'); }),
  ]);
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.text || 'script error');
  return r.result ? r.result.value : undefined;
}

async function cookieState() {
  try {
    const { cookies } = await cdp('Network.getCookies', { urls: ['https://www.tiktok.com/'] });
    return {
      cookie: cookies.map((c) => `${c.name}=${c.value}`).join('; '),
      loggedIn: cookies.some((c) => c.name === 'sessionid' && c.value),
    };
  } catch (e) {
    return { cookie: '', loggedIn: false };
  }
}

// ------------------------------------------------- scripts run in the page
// Plain function bodies; they only read page data and call the page's fetch.

const CTX = `(() => { try { return JSON.parse(document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__').textContent).__DEFAULT_SCOPE__['webapp.app-context'] || {}; } catch (e) { return {}; } })()`;

const readyScript = `(() => { const ctx = ${CTX}; return JSON.stringify({ url: location.href, user: ctx.user || null, region: ctx.region || null, zti: !!window._FETCH_SDK_INIT_ZTI }); })()`;

function callScript(req) {
  return `(async () => {
    const req = ${JSON.stringify(req)}, learned = ${JSON.stringify(learned)}, learnedCsrf = ${JSON.stringify(learnedCsrf)};
    const ctx = ${CTX};
    const lang = ctx.language || navigator.language || 'en';
    const loggedIn = !!ctx.user;
    const isWebcast = (req.base || '').includes('webcast') || (req.path || '').startsWith('/webcast/');
    const guestMode = (() => { try { return localStorage.getItem('guest-mode-flag') === '1'; } catch (e) { return false; } })();
    const rootReferer = (() => { try { return sessionStorage.getItem('webapp-session-referer') || document.referrer || ''; } catch (e) { return document.referrer || ''; } })();
    const verifyFp = (document.cookie.match(/s_v_web_id=(\\w+)/) || '')[1] || '';
    const common = req.raw ? {} : Object.assign({
      WebIdLastTime: String(ctx.webIdCreatedTime || Math.floor(Date.now() / 1000)),
      aid: '1988', app_language: lang, app_name: 'tiktok_web',
      browser_language: navigator.language, browser_name: navigator.appCodeName || 'Mozilla',
      browser_online: String(navigator.onLine),
      browser_platform: navigator.platform,
      browser_version: navigator.appVersion || navigator.userAgent.replace(/^Mozilla\\//, ''),
      channel: 'tiktok_web', cookie_enabled: String(navigator.cookieEnabled),
      device_id: String(ctx.wid || ''),
      focus_state: 'true',
      history_len: String(Math.max(1, history.length || 1)),
      is_fullscreen: 'false', is_page_visible: 'true', language: lang,
      odinId: String(ctx.odinId || ''), os: 'linux',
      priority_region: (ctx.user && ctx.user.region) || '',
      referer: document.referrer || '',
      root_referer: rootReferer,
      region: ctx.region || 'US',
      tz_name: Intl.DateTimeFormat().resolvedOptions().timeZone,
      webcast_language: lang,
    }, learned, {
      data_collection_enabled: (loggedIn || guestMode) ? 'true' : 'false',
      // Use 'web' on www endpoints (edge WAF drops /api/comment/list/ with web_pc),
      // while /webcast/* requires 'web_pc'.
      device_platform: isWebcast ? 'web_pc' : 'web',
      screen_height: String(screen.height || 900),
      screen_width: String(screen.width || 1280),
      user_is_login: loggedIn ? 'true' : 'false',
    });
    if (!req.raw && verifyFp && !common.verifyFp) common.verifyFp = verifyFp;
    const qs = new URLSearchParams(common);
    for (const [k, v] of Object.entries(req.params || {})) qs.set(k, String(v));
    for (const k of ['X-Bogus', 'X-Gnarly', 'X-Dynosaur', '_signature', 'msToken']) qs.delete(k);
    const q = qs.toString();
    const url = (req.base || 'https://www.tiktok.com') + req.path + (q ? '?' + q : '');
    const init = { method: req.method || 'GET', credentials: 'include', headers: Object.assign({}, req.headers || {}) };
    if (init.method !== 'GET') {
      const tok = learnedCsrf || ctx.csrfToken || '';
      if (tok && !init.headers['tt-csrf-token']) init.headers['tt-csrf-token'] = tok;
      if (!init.headers['content-type']) init.headers['content-type'] = 'application/x-www-form-urlencoded';
    }
    if (req.body != null) {
      init.body = typeof req.body === 'string' ? req.body : new URLSearchParams(req.body).toString();
    } else if (init.method !== 'GET') {
      init.body = '';
    }
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), 24000);
    init.signal = ctl.signal;
    try {
      const r = await fetch(url, init);
      let body;
      if (req.binary) {
        // Binary payloads (LIVE chat protobuf) travel as base64.
        const buf = new Uint8Array(await r.arrayBuffer());
        let bin = '';
        for (let i = 0; i < buf.length; i += 0x8000) bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
        body = btoa(bin);
      } else {
        body = await r.text();
      }
      return JSON.stringify({ status: r.status, body });
    } finally { clearTimeout(timer); }
  })().catch((e) => JSON.stringify({ status: 0, error: String(e) }))`;
}

function pageDataScript(p) {
  return `(async () => {
    const r = await fetch(String(new URL(${JSON.stringify(p)}, location.origin)), { credentials: 'include' });
    const html = await r.text();
    const m = html.match(/<script[^>]*id="__UNIVERSAL_DATA_FOR_REHYDRATION__"[^>]*>([\\s\\S]*?)<\\/script>/);
    let body = '';
    if (m) { try { body = JSON.stringify(JSON.parse(m[1]).__DEFAULT_SCOPE__ || {}); } catch (e) {} }
    return JSON.stringify({ status: r.status, body });
  })().catch((e) => JSON.stringify({ status: 0, error: String(e) }))`;
}

const universalScript = `(() => { const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__'); return JSON.stringify({ status: 200, body: el ? el.textContent : '{}' }); })()`;

// The hidden page is only a session host; keep its own feed from playing.
const pauseScript = `document.querySelectorAll('video,audio').forEach((m) => { try { if (!m.paused) m.pause(); } catch (e) {} })`;

/// Run a script that resolves to JSON {status, body|error}.
async function evalJson(script) {
  try {
    const out = await pageEval(script);
    let o = null;
    try { o = JSON.parse(out); } catch (e) {}
    if (!o) return { status: 0, error: 'no result from page' };
    return o;
  } catch (e) {
    return { status: 0, error: e.message };
  }
}

/// Run a script that resolves to JSON {status, body|error} and report it.
function answer(id, script) {
  evalJson(script).then((o) => {
    if (o.error) emit({ type: 'resp', id, status: 0, error: o.error });
    else emit({ type: 'resp', id, status: o.status, body: o.body });
  });
}

// Tracks boundary IDs for /api/creator/item_list/ fallback pagination so page
// boundaries never duplicate or drop items.
const creatorCursors = new Map(); // `${secUid}:${cursor}` -> { itemId, ids: Set<string> }

function rememberCreatorCursor(key, value) {
  creatorCursors.set(key, value);
  if (creatorCursors.size > 200) {
    const oldest = creatorCursors.keys().next().value;
    if (oldest !== undefined) creatorCursors.delete(oldest);
  }
}

/// Fallback for /api/post/item_list/ when TikTok's edge drops it with an empty
/// HTTP 200 (tt_orcas_res: 1). /api/creator/item_list/ returns the same item
/// objects and paginates backward by millisecond createTime with max count=15.
async function fetchCreatorItemList(cmd) {
  const secUid = String(cmd.params.secUid || '');
  const reqCursor = String(cmd.params.cursor || '0');
  const count = String(Math.min(Math.max(1, Number(cmd.params.count) || 15), 15));
  const prev = creatorCursors.get(`${secUid}:${reqCursor}`) || null;

  const callCreator = (cursor, itemID) => evalJson(callScript(Object.assign({}, cmd, {
    path: '/api/creator/item_list/',
    params: { secUid, count, cursor, type: '1', itemID },
  })));

  let out = await callCreator(reqCursor, prev ? prev.itemId : '0');
  if (out.error || out.status !== 200 || !out.body) return out;

  let j;
  try { j = JSON.parse(out.body); } catch (e) { return out; }

  let rawItems = Array.isArray(j.itemList) ? j.itemList : [];
  let filtered = prev ? rawItems.filter((x) => !prev.ids.has(String(x && x.id))) : rawItems;

  // If every returned item overlapped the previous page boundary, step back 1s
  // so pagination never stalls.
  if (filtered.length === 0 && rawItems.length > 0 && j.hasMorePrevious) {
    const lastCt = Number(rawItems[rawItems.length - 1].createTime || 0);
    if (lastCt > 1) {
      const retry = await callCreator(String((lastCt - 1) * 1000), '0');
      if (!retry.error && retry.status === 200 && retry.body) {
        try {
          const rj = JSON.parse(retry.body);
          j = rj;
          rawItems = Array.isArray(j.itemList) ? j.itemList : [];
          filtered = prev ? rawItems.filter((x) => !prev.ids.has(String(x && x.id))) : rawItems;
        } catch (e) {}
      }
    }
  }

  const lastRaw = rawItems.length ? rawItems[rawItems.length - 1] : null;
  const lastCt = lastRaw ? Number(lastRaw.createTime || 0) : 0;
  const nextCursor = lastCt > 0 ? String(lastCt * 1000) : '0';
  j.itemList = filtered;
  j.cursor = nextCursor;
  j.hasMore = Boolean(j.hasMorePrevious) && nextCursor !== '0' && filtered.length > 0;

  if (j.hasMore) {
    rememberCreatorCursor(`${secUid}:${nextCursor}`, {
      itemId: String((lastRaw && lastRaw.id) || '0'),
      ids: new Set(rawItems.map((x) => String(x && x.id))),
    });
  }
  return { status: 200, body: JSON.stringify(j) };
}

function answerCall(id, cmd) {
  const isPostList = cmd.path === '/api/post/item_list/' &&
    (!cmd.method || cmd.method === 'GET') &&
    cmd.params && cmd.params.secUid;
  if (!isPostList) return answer(id, callScript(cmd));

  (async () => {
    const secUid = String(cmd.params.secUid);
    const reqCursor = String(cmd.params.cursor || '0');
    let out;
    if (creatorCursors.has(`${secUid}:${reqCursor}`)) {
      out = await fetchCreatorItemList(cmd);
    } else {
      out = await evalJson(callScript(cmd));
      if (!out.error && out.status === 200 && (!out.body || !out.body.trim())) {
        log('/api/post/item_list/ returned empty 200; falling back to /api/creator/item_list/');
        out = await fetchCreatorItemList(cmd);
      }
    }
    if (out.error) emit({ type: 'resp', id, status: 0, error: out.error });
    else emit({ type: 'resp', id, status: out.status, body: out.body });
  })();
}

// --------------------------------------------------------------- browser

// Debug aid: the last few write requests the pages made (URL, headers, body,
// and response metadata/status), as seen by DevTools. Read with "netlog".
const netlog = [];
const netlogByKey = new Map();
let netlogSeq = 0;
const CAPTURE_RESP_RE = /\/api\/(commit\/item\/digg|item\/collect|commit\/follow\/user|comment\/publish|comment\/digg)|\/tiktok\/v1\/upvote\//;
function logWrite(msg) {
  const p = msg.params || {};
  const key = (msg.sessionId || '') + ':' + p.requestId;
  if (msg.method === 'Network.requestWillBeSent') {
    const r = p.request;
    if (r.method === 'GET' || !/tiktok\.com/.test(r.url)) return;
    const entry = {
      seq: ++netlogSeq, id: p.requestId, sessionId: msg.sessionId || null,
      method: r.method, url: r.url, headers: r.headers, body: r.postData || null,
      status: 0, len: null, orcas: null, resp: null,
    };
    netlog.push(entry);
    netlogByKey.set(key, entry);
    if (netlog.length > 40) {
      const old = netlog.shift();
      netlogByKey.delete((old.sessionId || '') + ':' + old.id);
    }
  } else if (msg.method === 'Network.requestWillBeSentExtraInfo') {
    const e = netlog.find((x) => x.id === p.requestId && (!msg.sessionId || x.sessionId === msg.sessionId));
    if (e) e.headers = Object.assign({}, e.headers, p.headers);
  } else if (msg.method === 'Network.responseReceived') {
    const e = netlogByKey.get(key);
    if (e) {
      const resp = p.response || {};
      const h = resp.headers || {};
      e.status = resp.status || 0;
      e.orcas = h['tt_orcas_res'] || h['Tt_Orcas_Res'] || null;
      const cl = h['content-length'] ?? h['Content-Length'];
      if (cl !== undefined) e.len = Number(cl);
    }
  } else if (msg.method === 'Network.loadingFinished') {
    const e = netlogByKey.get(key);
    if (e) {
      if (e.len === null && p.encodedDataLength !== undefined) e.len = p.encodedDataLength;
      if (CAPTURE_RESP_RE.test(e.url)) {
        cdp('Network.getResponseBody', { requestId: e.id }, e.sessionId)
          .then((r) => {
            if (r && typeof r.body === 'string') {
              e.resp = r.body.slice(0, 512);
              e.len = r.body.length;
            }
          })
          .catch(() => {});
      }
    }
  }
}

function onEvent(msg) {
  if (msg.method && (msg.method.startsWith('Network.requestWillBeSent') ||
      msg.method === 'Network.responseReceived' || msg.method === 'Network.loadingFinished')) {
    logWrite(msg);
  }
  if (msg.sessionId !== session) return;
  switch (msg.method) {
    case 'Network.requestWillBeSent':
      learn(msg.params.request.url, msg.params.request.headers);
      break;
    case 'Page.frameNavigated':
      if (!msg.params.frame.parentId) emit({ type: 'page', finished: false, url: msg.params.frame.url });
      break;
    case 'Page.loadEventFired':
      (async () => {
        const gen = generation;
        const s = await cookieState();
        await sleep(400);
        // Wait for TikTok's TicketGuard (ZTI) SDK before signalling ready so early
        // requests carry valid security headers.
        for (let i = 0; i < 18 && gen === generation; i++) {
          let info = {};
          try { info = JSON.parse(await pageEval(readyScript, 5000)); } catch (e) {}
          const onTiktok = typeof info.url === 'string' && /^https:\/\/[^/]*tiktok\.com\//.test(info.url);
          if (!onTiktok || info.zti || i === 17) {
            if (gen !== generation) return;
            emit({ type: 'page', finished: true, url: info.url || '', loggedIn: s.loggedIn });
            emit({ type: 'ready', url: info.url || '', user: info.user || null, region: info.region || null, signer: true });
            return;
          }
          await sleep(300);
        }
      })();
      break;
  }
}

/// Enable Page/Network and set realistic desktop screen dimensions + focus on a tab.
/// Without Emulation.setDeviceMetricsOverride, --ozone-platform=headless reports 1x1 screen size.
async function setupTab(sess) {
  await cdp('Page.enable', {}, sess);
  await cdp('Network.enable', {}, sess);
  await cdp('Emulation.setDeviceMetricsOverride', {
    width: 1280, height: 900, deviceScaleFactor: 1, mobile: false, screenWidth: 1280, screenHeight: 900,
  }, sess).catch(() => {});
  await cdp('Emulation.setFocusEmulationEnabled', { enabled: true }, sess).catch(() => {});
}

async function startBrowser(show, url) {
  const gen = ++generation;
  const exe = findBrowser();
  if (!exe) throw new Error('no Chromium-family browser found (set TTU_BROWSER)');
  const args = [
    `--user-data-dir=${dataDir}`, '--no-first-run', '--no-default-browser-check',
    '--disable-session-crashed-bubble', '--hide-crash-restore-bubble',
  ];
  let port = 0;
  if (show) {
    // An ordinary browser window: no DevTools, nothing attached. Sign-in
    // providers refuse remotely controlled browsers. We wait for it to close.
    args.push('--window-size=480,820', `--app=${url || HOME}`);
  } else {
    port = await freePort();
    args.push(`--remote-debugging-port=${port}`, '--ozone-platform=headless',
      '--window-size=1280,900', '--mute-audio', 'about:blank');
  }
  visible = show;
  child = spawn(exe, args, { stdio: ['ignore', 'ignore', process.env.TTU_DEBUG ? 'inherit' : 'ignore'] });
  const mine = child;
  child.on('exit', () => {
    if (quitting || gen !== generation) return;
    // The user closed the visible window (or the browser died): back to hidden.
    if (mine === child) {
      child = null;
      if (visible) emit({ type: 'window', visible: false });
      restart(false, null).catch((e) => log(String(e)));
    }
  });
  if (show) {
    ws = null; session = null;
    emit({ type: 'window', visible: true });
    return;
  }

  let endpoint = null;
  for (let i = 0; i < 150 && !endpoint; i++) {
    await sleep(100);
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      endpoint = (await r.json()).webSocketDebuggerUrl;
    } catch (e) {}
  }
  if (!endpoint) throw new Error('browser did not expose DevTools');
  ws = new WebSocket(endpoint);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('DevTools connect failed')); });
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const p = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message)); else p.resolve(msg.result);
    } else if (msg.method) {
      onEvent(msg);
    }
  };
  ws.onclose = () => { for (const p of pending.values()) p.reject(new Error('closed')); pending.clear(); };

  session = null;
  tabs.clear();
  let target = null;
  for (let i = 0; i < 50 && !target; i++) {
    const { targetInfos } = await cdp('Target.getTargets', {}, null);
    target = targetInfos.find((t) => t.type === 'page');
    if (!target) await sleep(100);
  }
  if (!target) throw new Error('no page target');
  session = (await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true }, null)).sessionId;
  await setupTab(session);
  await cdp('Page.navigate', { url: url || HOME });
  clearInterval(pauseTimer);
  pauseTimer = setInterval(() => { if (!visible && session) pageEval(pauseScript, 3000).catch(() => {}); }, 4000);
}

async function stopBrowser() {
  generation++;
  clearInterval(pauseTimer);
  learned = {}; learnedCsrf = '';
  netlogByKey.clear();
  creatorCursors.clear();
  const c = child;
  child = null;
  if (ws) {
    try { await Promise.race([cdp('Browser.close', {}, null), sleep(1500)]); } catch (e) {}
  } else if (c && c.exitCode === null) {
    try { c.kill('SIGTERM'); } catch (e) {}
  }
  try { ws && ws.close(); } catch (e) {}
  ws = null; session = null;
  if (c && c.exitCode === null) {
    await Promise.race([new Promise((r) => c.on('exit', r)), sleep(3000)]);
    if (c.exitCode === null) { try { c.kill('SIGKILL'); } catch (e) {} await sleep(300); }
  }
}

async function restart(show, url) {
  await stopBrowser();
  await startBrowser(show, url);
}

// -------------------------------------------------------------- commands

// A second hidden tab (direct messages). It is driven only through what a
// user could do: reading the rendered page and real keyboard/mouse input.
// Several named tabs can exist (cmd.tab, default "aux").
const tabs = new Map();  // name -> { targetId, session }

// Background tabs (visibilityState "hidden") ignore synthesized input, so a
// tab is brought to the front before clicking/typing in it. The browser runs
// without a window, so this is invisible to the user.
async function toFront(aux) {
  // Not cached: other tabs can take the front without us noticing.
  await cdp('Page.bringToFront', {}, aux.session).catch(() => {});
}

async function auxCommand(id, cmd) {
  const ok = (body) => emit({ type: 'resp', id, status: 200, body: typeof body === 'string' ? body : JSON.stringify(body) });
  const tabName = cmd.tab || 'aux';
  let aux = tabs.get(tabName) || null;
  try {
    if (cmd.op === 'close') {
      if (aux) { await cdp('Target.closeTarget', { targetId: aux.targetId }, null).catch(() => {}); tabs.delete(tabName); }
      return ok('closed');
    }
    if (cmd.op === 'open') {
      if (!aux) {
        const { targetId } = await cdp('Target.createTarget', { url: cmd.url || 'about:blank' }, null);
        const { sessionId } = await cdp('Target.attachToTarget', { targetId, flatten: true }, null);
        aux = { targetId, session: sessionId };
        tabs.set(tabName, aux);
        await setupTab(sessionId);
      } else if (cmd.url) {
        await cdp('Page.navigate', { url: cmd.url }, aux.session);
      }
      return ok('opened');
    }
    if (!aux) throw new Error('aux tab is not open');
    const s = aux.session;
    if (['click', 'type', 'key'].includes(cmd.op)) await toFront(aux);
    switch (cmd.op) {
      case 'exec': {
        const v = await pageEval(String(cmd.js), 20000, s);
        return ok(v === undefined ? '' : v);
      }
      case 'type':
        await cdp('Input.insertText', { text: String(cmd.text || '') }, s);
        return ok('typed');
      case 'key': {
        const key = cmd.key || 'Enter';
        const code = { Enter: 13, Escape: 27, Backspace: 8, Tab: 9 }[key] || 0;
        const base = { key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code };
        await cdp('Input.dispatchKeyEvent', Object.assign({ type: 'keyDown', text: key === 'Enter' ? '\r' : undefined }, base), s);
        await cdp('Input.dispatchKeyEvent', Object.assign({ type: 'keyUp' }, base), s);
        return ok('key');
      }
      case 'file': {
        // Put a local file on an <input type=file> (uploads), as if picked
        // in the file chooser. cmd.selector picks the input.
        const r = await cdp('Runtime.evaluate', { expression: `document.querySelector(${JSON.stringify(String(cmd.selector || 'input[type=file]'))})` }, s);
        const objectId = r.result && r.result.objectId;
        if (!objectId) throw new Error('file input not found');
        await cdp('DOM.setFileInputFiles', { files: [String(cmd.path)], objectId }, s);
        return ok('file set');
      }
      case 'click': {
        const p = { x: Number(cmd.x), y: Number(cmd.y), button: 'left', clickCount: 1 };
        await cdp('Input.dispatchMouseEvent', Object.assign({ type: 'mouseMoved' }, p), s);
        await cdp('Input.dispatchMouseEvent', Object.assign({ type: 'mousePressed' }, p), s);
        await cdp('Input.dispatchMouseEvent', Object.assign({ type: 'mouseReleased' }, p), s);
        return ok('clicked');
      }
      default:
        throw new Error('unknown aux op ' + cmd.op);
    }
  } catch (e) {
    emit({ type: 'resp', id, status: 0, error: e.message });
  }
}

let pendingUrl = null;
async function handle(cmd) {
  const id = cmd.id === undefined ? null : cmd.id;
  if (visible && ['call', 'pagedata', 'universal', 'cookies', 'aux', 'exec'].includes(cmd.cmd)) {
    // No page to talk to while the interactive window owns the profile.
    if (cmd.cmd === 'cookies') emit({ type: 'cookies', id, cookie: '', loggedIn: false, ua: '' });
    else emit({ type: 'resp', id, status: 0, error: 'the TikTok window is open; close it to continue' });
    return;
  }
  switch (cmd.cmd) {
    case 'call':
      answerCall(id, cmd);
      break;
    case 'pagedata':
      answer(id, pageDataScript(cmd.path || '/'));
      break;
    case 'universal':
      answer(id, universalScript);
      break;
    case 'cookies': {
      const s = await cookieState();
      let ua = '';
      try { ua = await pageEval('navigator.userAgent', 5000); } catch (e) {}
      emit({ type: 'cookies', id, cookie: s.cookie, loggedIn: s.loggedIn, ua });
      break;
    }
    case 'navigate':
      // A navigate directly followed by "show" belongs to the visible window.
      pendingUrl = cmd.url;
      await sleep(150);
      if (pendingUrl === cmd.url && !lookahead('show')) {
        pendingUrl = null;
        if (!visible) await cdp('Page.navigate', { url: cmd.url }).catch(() => {});
      }
      break;
    case 'show': {
      const url = pendingUrl;
      pendingUrl = null;
      if (!visible) await restart(true, url);
      break;
    }
    case 'hide':
      if (visible) { emit({ type: 'window', visible: false }); await restart(false, null); }
      break;
    case 'reset':
      pendingUrl = null;
      if (visible) break;
      learned = {}; learnedCsrf = '';
      netlog.length = 0; netlogByKey.clear();
      creatorCursors.clear();
      try {
        await cdp('Network.clearBrowserCookies');
        await Promise.race([cdp('Storage.clearDataForOrigin', { origin: 'https://www.tiktok.com', storageTypes: 'all' }), sleep(3000)]);
      } catch (e) {}
      await cdp('Page.navigate', { url: HOME }).catch(() => {});
      break;
    case 'aux':
      auxCommand(id, cmd);
      break;
    case 'netlog': {
      const want = cmd.match ? new RegExp(cmd.match) : null;
      const out = netlog.filter((x) => !want || want.test(x.url)).map((x) => {
        const h = {};
        for (const [k, v] of Object.entries(x.headers || {})) {
          // Never hand out session cookies; long values are shortened.
          if (/^cookie$/i.test(k)) continue;
          h[k] = String(v).length > 80 ? String(v).slice(0, 40) + '…(' + String(v).length + ')' : v;
        }
        return { seq: x.seq, method: x.method, url: x.url, headers: h, body: x.body, status: x.status, len: x.len, orcas: x.orcas, resp: x.resp };
      });
      emit({ type: 'resp', id, status: 200, body: JSON.stringify(out) });
      break;
    }
    case 'exec':
      // Debug aid: evaluate an expression and return its value as the body.
      pageEval(String(cmd.js), 15000)
        .then((v) => emit({ type: 'resp', id, status: 200, body: typeof v === 'string' ? v : JSON.stringify(v) }))
        .catch((e) => emit({ type: 'resp', id, status: 0, error: e.message }));
      break;
    case 'eval':
      if (typeof cmd.js === 'string' && !visible) pageEval(cmd.js, 10000).catch(() => {});
      break;
    case 'quit':
      await shutdown();
      break;
    default:
      log(`unknown cmd ${cmd.cmd}`);
  }
}

// Commands run in order (API calls themselves do not block the queue);
// `lookahead` peeks at what is queued next.
const backlog = [];
const lookahead = (name) => backlog.length > 0 && backlog[0].cmd === name;
let busy = false;
async function pump() {
  if (busy) return;
  busy = true;
  while (backlog.length) {
    const cmd = backlog.shift();
    try { await handle(cmd); } catch (e) { log(`${cmd.cmd} failed: ${e.message}`); }
  }
  busy = false;
}

async function shutdown() {
  if (quitting) return;
  quitting = true;
  await stopBrowser();
  process.exit(0);
}

(async () => {
  try {
    await startBrowser(process.argv.includes('--show'), null);
  } catch (e) {
    log(String(e));
    process.exit(1);
  }
  const rl = readline.createInterface({ input: process.stdin });
  rl.on('line', (line) => {
    try { backlog.push(JSON.parse(line)); } catch (e) { return log(`bad command: ${e}`); }
    pump();
  });
  rl.on('close', shutdown);  // parent went away
  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
})();
