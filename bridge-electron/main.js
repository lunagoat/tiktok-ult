// ttu-bridge (Electron/Chromium engine): same JSON-lines protocol as the
// WebKit bridge in ../bridge. A hidden offscreen-rendered tiktok.com page
// serves API calls; a normal window sharing the same session appears only
// for login, messages and the like.
const { app, BrowserWindow, ipcMain, session } = require('electron');
const path = require('path');
const os = require('os');
const readline = require('readline');

const HOME = 'https://www.tiktok.com/foryou';
const dataDir = path.join(
  process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local', 'share'),
  'tiktok-ult', 'electron');
app.setPath('userData', dataDir);
app.setName('tiktok-ult');
// Identify as plain Chrome (drop the app and Electron tokens). TikTok accepts
// reads from an "Electron" client but silently discards likes/favourites.
// TTU_HONEST_UA=1 keeps Electron's own user agent.
if (!process.env.TTU_HONEST_UA) {
  app.userAgentFallback = app.userAgentFallback
    .replace(/ tiktok-ult\/\S+/i, '')
    .replace(/ Electron\/\S+/, '')
    .replace(/Chrome\/(\d+)\.\S+/, 'Chrome/$1.0.0.0');
}

const emit = (o) => process.stdout.write('@ttu ' + (typeof o === 'string' ? o : JSON.stringify(o)) + '\n');

let worker = null;   // hidden page that answers API calls
let visible = null;  // on-demand interactive window
let pendingUrl = null;

const prefs = () => ({
  preload: path.join(__dirname, 'preload.js'),
  contextIsolation: false,
  sandbox: false,
  nodeIntegration: false,
  backgroundThrottling: false,
});

async function loginState() {
  const cookies = await session.defaultSession.cookies.get({ url: 'https://www.tiktok.com/' });
  return {
    cookie: cookies.map((c) => `${c.name}=${c.value}`).join('; '),
    loggedIn: cookies.some((c) => c.name === 'sessionid' && c.value),
  };
}

function watchPage(wc) {
  wc.on('did-start-navigation', (_e, url, _inPlace, isMainFrame) => {
    if (isMainFrame && wc === worker.webContents) emit({ type: 'page', finished: false, url });
  });
  wc.on('did-finish-load', async () => {
    const { loggedIn } = await loginState();
    emit({ type: 'page', finished: true, url: wc.getURL(), loggedIn });
  });
}

function createWorker() {
  worker = new BrowserWindow({
    show: false, width: 1280, height: 900,
    webPreferences: Object.assign(prefs(), { offscreen: true }),
  });
  worker.webContents.setFrameRate(1);
  worker.webContents.setAudioMuted(true);
  watchPage(worker.webContents);
  worker.loadURL(HOME);
}

function showWindow(url) {
  if (visible && !visible.isDestroyed()) {
    if (url) visible.loadURL(url);
    visible.show();
    visible.focus();
  } else {
    visible = new BrowserWindow({
      width: 480, height: 820, title: 'TikTok — tiktok-ult', autoHideMenuBar: true,
      webPreferences: prefs(),
    });
    watchPage(visible.webContents);
    visible.on('closed', () => {
      visible = null;
      emit({ type: 'window', visible: false });
      // Pick up whatever changed in the session (e.g. a fresh login).
      if (worker && !worker.isDestroyed()) worker.loadURL(HOME);
    });
    visible.loadURL(url || HOME);
  }
  emit({ type: 'window', visible: true });
}

function hideWindow() {
  if (visible && !visible.isDestroyed()) visible.close();
  else emit({ type: 'window', visible: false });
}

const js = (code) => worker.webContents.executeJavaScript(code, true).catch(() => {});

async function handle(cmd) {
  const id = cmd.id === undefined ? null : cmd.id;
  switch (cmd.cmd) {
    case 'call':
      js(`window.__ttu&&window.__ttu.call(${JSON.stringify(id)},${JSON.stringify(cmd)})`);
      break;
    case 'pagedata':
      js(`window.__ttu&&window.__ttu.pagedata(${JSON.stringify(id)},${JSON.stringify(cmd.path || '/')})`);
      break;
    case 'universal':
      js(`window.__ttu&&window.__ttu.universal(${JSON.stringify(id)})`);
      break;
    case 'cookies': {
      const s = await loginState();
      emit({ type: 'cookies', id, cookie: s.cookie, loggedIn: s.loggedIn, ua: worker.webContents.getUserAgent() });
      break;
    }
    case 'navigate':
      // A navigate immediately followed by "show" is meant for the visible
      // window; hold it briefly to see which it is.
      pendingUrl = cmd.url;
      setTimeout(() => {
        if (pendingUrl === cmd.url) {
          pendingUrl = null;
          worker.loadURL(cmd.url);
        }
      }, 150);
      break;
    case 'show': {
      const url = pendingUrl;
      pendingUrl = null;
      showWindow(url);
      break;
    }
    case 'hide':
      hideWindow();
      break;
    case 'reset':
      // Drop the whole session (cookies, storage, caches) and start over.
      pendingUrl = null;
      // Bounded: some storage backends never report completion.
      await Promise.race([
        session.defaultSession.clearStorageData({
          storages: ['cookies', 'localstorage', 'indexdb', 'serviceworkers', 'cachestorage'],
        }),
        new Promise((r) => setTimeout(r, 3000)),
      ]).catch(() => {});
      worker.loadURL(HOME);
      break;
    case 'exec': {
      // Run a script in the page and return its (awaited) result.
      try {
        const out = await worker.webContents.executeJavaScript(String(cmd.js), true);
        emit({ type: 'resp', id, status: 200, body: typeof out === 'string' ? out : JSON.stringify(out) });
      } catch (e) {
        emit({ type: 'resp', id, status: 0, error: String(e) });
      }
      break;
    }
    case 'eval':
      if (typeof cmd.js === 'string') js(cmd.js);
      break;
    case 'quit':
      app.quit();
      break;
    default:
      if (id !== null) emit({ type: 'resp', id, status: 0, error: 'unsupported' });
      process.stderr.write(`ttu-bridge: unknown cmd ${cmd.cmd}\n`);
  }
}

ipcMain.on('ttu', (_e, body) => emit(body));
app.on('window-all-closed', () => {});  // the hidden worker keeps us alive

app.whenReady().then(() => {
  createWorker();
  if (process.argv.includes('--show')) showWindow(HOME);
  const rl = readline.createInterface({ input: process.stdin });
  // Commands run strictly in order (a reset must finish before the login
  // window that follows it opens).
  let queue = Promise.resolve();
  rl.on('line', (line) => {
    queue = queue
      .then(() => handle(JSON.parse(line)))
      .catch((e) => process.stderr.write(`ttu-bridge: bad command: ${e}\n`));
  });
  rl.on('close', () => app.quit());  // parent went away
});
