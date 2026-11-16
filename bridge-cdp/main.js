#!/usr/bin/env node
// ttu-bridge (real-browser engine): drives an installed Chromium-family
// browser (Helium, Chromium, Chrome, ...) through the DevTools protocol, with
// its own profile. Same JSON-lines protocol as the other bridges.
//
// Hidden mode runs the browser without any window (--ozone-platform=headless,
// which is the full browser, not "headless mode"). Because one profile can
// only be open in one browser process, "show" restarts the browser with a
// visible app-style window and "hide" restarts it hidden again.
'use strict';
const { spawn, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const readline = require('readline');

const HOME = 'https://www.tiktok.com/foryou';
const dataDir = path.join(
  process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share'), 'tiktok-ult', 'browser');
fs.mkdirSync(dataDir, { recursive: true });

const emit = (o) => process.stdout.write('@ttu ' + (typeof o === 'string' ? o : JSON.stringify(o)) + '\n');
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

const injectSrc = (() => {
  for (const f of [path.join(__dirname, 'inject.js'), path.join(__dirname, '..', 'bridge', 'src', 'inject.js')]) {
    if (fs.existsSync(f)) return fs.readFileSync(f, 'utf8');
  }
  throw new Error('inject.js not found');
})();
const PRELUDE = 'window.ipc={postMessage:(s)=>{try{window.__ttuPost(String(s))}catch(e){}}};\n';

let child = null;      // browser process
let ws = null;         // DevTools connection
let session = null;    // attached page session id
let visible = false;
let nextId = 1;
const pending = new Map();
let quitting = false;
let generation = 0;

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

function onEvent(msg) {
  if (msg.sessionId !== session) return;
  switch (msg.method) {
    case 'Runtime.bindingCalled':
      if (msg.params.name === '__ttuPost') emit(msg.params.payload);
      break;
    case 'Page.frameStartedLoading':
      break;
    case 'Page.frameNavigated':
      if (!msg.params.frame.parentId) emit({ type: 'page', finished: false, url: msg.params.frame.url });
      break;
    case 'Page.loadEventFired':
      (async () => {
        const s = await cookieState();
        let url = '';
        try { url = (await cdp('Runtime.evaluate', { expression: 'location.href', returnByValue: true })).result.value; } catch (e) {}
        emit({ type: 'page', finished: true, url, loggedIn: s.loggedIn });
      })();
      break;
  }
}

async function startBrowser(show, url) {
  const gen = ++generation;
  const exe = findBrowser();
  if (!exe) throw new Error('no Chromium-family browser found (set TTU_BROWSER)');
  const portFile = path.join(dataDir, 'DevToolsActivePort');
  try { fs.unlinkSync(portFile); } catch (e) {}
  const args = [
    `--user-data-dir=${dataDir}`, '--no-first-run',
    '--no-default-browser-check', '--disable-session-crashed-bubble', '--hide-crash-restore-bubble',
    '--password-store=basic',
  ];
  if (show) {
    // The interactive window is a completely ordinary browser launch: no
    // DevTools port and nothing injected. Sign-in providers (Google, and
    // TikTok's own checks) refuse browsers that are under remote control.
    // We simply wait for the user to close it.
    args.push('--window-size=480,820', `--app=${url || HOME}`);
  } else {
    args.push('--remote-debugging-port=0', '--ozone-platform=headless', '--window-size=1280,900',
      '--mute-audio', 'about:blank');
  }
  visible = show;
  child = spawn(exe, args, { stdio: ['ignore', 'ignore', process.env.TTU_DEBUG ? 'inherit' : 'ignore'] });
  const mine = child;
  child.on('exit', () => {
    if (quitting || gen !== generation) return;
    // The user closed the visible window (or the browser died): go back to hidden.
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

  // Wait for the DevTools endpoint.
  let endpoint = null;
  for (let i = 0; i < 150 && !endpoint; i++) {
    await sleep(100);
    try {
      const [port, wsPath] = fs.readFileSync(portFile, 'utf8').trim().split('\n');
      if (port && wsPath) endpoint = `ws://127.0.0.1:${port}${wsPath}`;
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

  // Attach to the page and instrument it before any page script runs.
  session = null;
  let target = null;
  for (let i = 0; i < 50 && !target; i++) {
    const { targetInfos } = await cdp('Target.getTargets', {}, null);
    target = targetInfos.find((t) => t.type === 'page');
    if (!target) await sleep(100);
  }
  if (!target) throw new Error('no page target');
  session = (await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true }, null)).sessionId;
  await cdp('Page.enable');
  await cdp('Runtime.enable');
  await cdp('Network.enable');
  await cdp('Runtime.addBinding', { name: '__ttuPost' });
  await cdp('Page.addScriptToEvaluateOnNewDocument', { source: PRELUDE + injectSrc });
  await cdp('Page.navigate', { url: url || HOME });
}

async function stopBrowser() {
  generation++;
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

const evalJs = (expression) => cdp('Runtime.evaluate', { expression, awaitPromise: false }).catch(() => {});

let pendingUrl = null;
async function handle(cmd) {
  const id = cmd.id === undefined ? null : cmd.id;
  if (visible && ['call', 'pagedata', 'universal', 'cookies'].includes(cmd.cmd)) {
    // No page to talk to while the interactive window owns the profile.
    if (cmd.cmd === 'cookies') emit({ type: 'cookies', id, cookie: '', loggedIn: false, ua: '' });
    else emit({ type: 'resp', id, status: 0, error: 'the TikTok window is open; close it to continue' });
    return;
  }
  switch (cmd.cmd) {
    case 'call':
      await evalJs(`window.__ttu&&window.__ttu.call(${JSON.stringify(id)},${JSON.stringify(cmd)})`);
      break;
    case 'pagedata':
      await evalJs(`window.__ttu&&window.__ttu.pagedata(${JSON.stringify(id)},${JSON.stringify(cmd.path || '/')})`);
      break;
    case 'universal':
      await evalJs(`window.__ttu&&window.__ttu.universal(${JSON.stringify(id)})`);
      break;
    case 'cookies': {
      const s = await cookieState();
      let ua = '';
      try { ua = (await cdp('Runtime.evaluate', { expression: 'navigator.userAgent', returnByValue: true })).result.value; } catch (e) {}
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
      try {
        await cdp('Network.clearBrowserCookies');
        await Promise.race([cdp('Storage.clearDataForOrigin', { origin: 'https://www.tiktok.com', storageTypes: 'all' }), sleep(3000)]);
      } catch (e) {}
      await cdp('Page.navigate', { url: HOME }).catch(() => {});
      break;
    case 'eval':
      if (typeof cmd.js === 'string' && !visible) await evalJs(cmd.js);
      break;
    case 'quit':
      await shutdown();
      break;
    default:
      log(`unknown cmd ${cmd.cmd}`);
  }
}

// Commands run strictly in order; `lookahead` peeks at what is queued next.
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
