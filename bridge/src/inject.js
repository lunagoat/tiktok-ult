// Injected into tiktok.com at document-start by ttu-bridge.
// - Captures the web app's own /api/ responses and forwards them to the host.
// - Exposes __ttu.call() so the host can make API requests through the page's
//   own (signing) fetch, with the session's cookies.
(() => {
  if (window.__ttu || window.top !== window) return;
  if (!/(^|\.)tiktok\.com$/.test(location.hostname)) return;

  const post = (o) => {
    try { window.ipc.postMessage(JSON.stringify(o)); } catch (e) {}
  };

  // The page is only a signing/session host: never let it play (or keep
  // buffering) its own videos. The login/messages UI does not need media.
  try {
    HTMLMediaElement.prototype.play = function () { return Promise.resolve(); };
    Object.defineProperty(HTMLMediaElement.prototype, 'autoplay', { set() {}, get() { return false; } });
    setInterval(() => {
      document.querySelectorAll('video,audio').forEach((m) => {
        try { if (!m.paused) m.pause(); m.muted = true; m.preload = 'none'; } catch (e) {}
      });
    }, 3000);
  } catch (e) {}

  const SIGN_PARAMS = ['X-Bogus', 'X-Gnarly', 'X-Dynosaur', '_signature', 'msToken'];
  // Parameters that belong to one endpoint, never to the shared template.
  const COMMON_KEYS = [
    'WebIdLastTime', 'aid', 'app_language', 'app_name', 'browser_language',
    'browser_name', 'browser_online', 'browser_platform', 'browser_version',
    'channel', 'cookie_enabled', 'device_id', 'language', 'odinId', 'os',
    'priority_region', 'referer', 'region', 'tz_name', 'webcast_language',
  ];

  const state = { tmpl: null };

  const isApi = (u) => {
    try {
      const url = new URL(u, location.href);
      return /tiktok\.com$/.test(url.hostname) &&
        (url.pathname.startsWith('/api/') || url.pathname.startsWith('/webcast/') ||
         url.pathname.startsWith('/tiktok/'));
    } catch (e) { return false; }
  };

  const learn = (u) => {
    try {
      const url = new URL(u, location.href);
      if (!url.searchParams.get('aid') || !url.searchParams.get('device_id')) return;
      const t = {};
      for (const k of COMMON_KEYS) {
        const v = url.searchParams.get(k);
        if (v !== null) t[k] = v;
      }
      const first = !state.tmpl;
      state.tmpl = Object.assign(state.tmpl || {}, t);
      if (first) post({ type: 'template', keys: Object.keys(t).length });
    } catch (e) {}
  };

  const fallbackTemplate = () => {
    let ctx = {};
    try {
      const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
      ctx = JSON.parse(el.textContent).__DEFAULT_SCOPE__['webapp.app-context'] || {};
    } catch (e) {}
    const lang = ctx.language || navigator.language || 'en';
    return {
      WebIdLastTime: String(ctx.webIdCreatedTime || Math.floor(Date.now() / 1000)),
      aid: '1988',
      app_language: lang,
      app_name: 'tiktok_web',
      browser_language: navigator.language,
      browser_name: 'Mozilla',
      browser_online: 'true',
      browser_platform: navigator.platform,
      browser_version: navigator.userAgent.replace(/^Mozilla\//, ''),
      channel: 'tiktok_web',
      cookie_enabled: 'true',
      device_id: String(ctx.wid || ''),
      device_platform: 'web_pc',
      focus_state: 'true',
      history_len: '3',
      is_fullscreen: 'false',
      is_page_visible: 'true',
      language: lang,
      odinId: String(ctx.odinId || ''),
      os: 'linux',
      priority_region: ctx.user ? (ctx.user.region || '') : '',
      referer: '',
      region: ctx.region || 'US',
      screen_height: String(screen.height),
      screen_width: String(screen.width),
      tz_name: Intl.DateTimeFormat().resolvedOptions().timeZone,
      user_is_login: ctx.user ? 'true' : 'false',
      webcast_language: lang,
    };
  };

  const capture = (url, status, text, via) => {
    learn(url);
    try { (state.last = state.last || {})[new URL(url, location.href).pathname] = { url: String(url), via }; } catch (e) {}
    let path = '';
    try { path = new URL(url, location.href).pathname; } catch (e) {}
    post({ type: 'captured', path, url: String(url), status, body: text });
  };

  // ---- fetch hook (installed before TikTok's SDK wraps fetch, so we sit
  // innermost and see final, signed URLs) ----
  const nativeFetch = window.fetch;
  const hookedFetch = function (input, init) {
    const url = typeof input === 'string' ? input : (input && input.url) || String(input);
    const own = init && init.__ttu;
    try {
      const method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      if (method !== 'GET' && isApi(url)) {
        const h = {};
        const src = (init && init.headers) || (input && input.headers);
        if (src) {
          if (typeof src.forEach === 'function') src.forEach((v, k) => { h[k] = v; });
          else Object.assign(h, src);
        }
        state.csrfSeen = h['tt-csrf-token'] || h['x-secsdk-csrf-token'] || state.csrfSeen;
        post({ type: 'request', via: 'fetch', method, url: String(url), headers: h,
               body: init && typeof init.body === 'string' ? init.body.slice(0, 2000) : null });
      }
    } catch (e) {}
    const p = nativeFetch.apply(this, arguments);
    if (!own && isApi(url)) {
      p.then((r) => {
        r.clone().text().then((t) => capture(url, r.status, t, 'fetch')).catch(() => {});
      }).catch(() => {});
    } else if (own) {
      learn(url);
    }
    return p;
  };
  window.fetch = hookedFetch;

  // ---- XHR hook ----
  const xo = XMLHttpRequest.prototype.open;
  const xs = XMLHttpRequest.prototype.send;
  const xh = XMLHttpRequest.prototype.setRequestHeader;
  XMLHttpRequest.prototype.open = function (method, url) {
    this.__ttuUrl = url;
    this.__ttuMethod = String(method || 'GET').toUpperCase();
    this.__ttuHeaders = {};
    return xo.apply(this, arguments);
  };
  XMLHttpRequest.prototype.setRequestHeader = function (k, v) {
    try { (this.__ttuHeaders = this.__ttuHeaders || {})[k] = v; } catch (e) {}
    return xh.apply(this, arguments);
  };
  XMLHttpRequest.prototype.send = function () {
    const url = this.__ttuUrl;
    try {
      if (url && isApi(url) && this.__ttuMethod && this.__ttuMethod !== 'GET') {
        const b = arguments[0];
        post({ type: 'request', via: 'xhr', method: this.__ttuMethod, url: String(url), headers: this.__ttuHeaders || {},
               body: typeof b === 'string' ? b.slice(0, 2000) : null });
      }
    } catch (e) {}
    if (url && isApi(url)) {
      this.addEventListener('load', () => {
        try {
          const rt = this.responseType;
          if (rt === '' || rt === 'text') capture(this.responseURL || url, this.status, this.responseText, 'xhr');
          else if (rt === 'json') capture(this.responseURL || url, this.status, JSON.stringify(this.response), 'xhr');
        } catch (e) {}
      });
    }
    return xs.apply(this, arguments);
  };

  const call = async (id, req) => {
    try {
      const isWebcast = (req.base || '').includes('webcast') || (req.path || '').startsWith('/webcast/');
      const common = req.raw ? {} : Object.assign({}, state.tmpl || fallbackTemplate(), {
        data_collection_enabled: (state.tmpl && state.tmpl.user_is_login === 'true') || (document.cookie.includes('sessionid=')) ? 'true' : 'false',
        device_platform: isWebcast ? 'web_pc' : 'web',
        screen_height: String(screen.height),
        screen_width: String(screen.width),
      });
      const qs = new URLSearchParams(common);
      for (const [k, v] of Object.entries(req.params || {})) qs.set(k, String(v));
      for (const k of SIGN_PARAMS) qs.delete(k);
      const q = qs.toString();
      const url = (req.base || 'https://www.tiktok.com') + req.path + (q ? '?' + q : '');
      const init = {
        method: req.method || 'GET',
        credentials: 'include',
        headers: Object.assign({}, req.headers || {}),
        __ttu: true,
      };
      if (init.method !== 'GET' && !init.headers['tt-csrf-token']) {
        // Write requests need the page's CSRF token.
        let tok = state.csrfSeen || '';
        if (!tok) {
          try {
            const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
            tok = JSON.parse(el.textContent).__DEFAULT_SCOPE__['webapp.app-context'].csrfToken || '';
          } catch (e) {}
        }
        if (tok) init.headers['tt-csrf-token'] = tok;
        if (!init.headers['content-type']) init.headers['content-type'] = 'application/x-www-form-urlencoded';
      }
      if (req.body != null) {
        if (typeof req.body === 'string') {
          init.body = req.body;
        } else {
          init.body = new URLSearchParams(req.body).toString();
          if (!init.headers['content-type']) init.headers['content-type'] = 'application/x-www-form-urlencoded';
        }
      } else if (init.method !== 'GET') {
        init.body = '';
      }
      // window.fetch here is whatever the page installed on top of ours,
      // i.e. the signing wrapper.
      const r = await window.fetch(url, init);
      let text;
      if (req.binary) {
        // Binary payloads (LIVE chat protobuf) travel as base64.
        const buf = new Uint8Array(await r.arrayBuffer());
        let bin = '';
        for (let i = 0; i < buf.length; i += 0x8000) bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
        text = btoa(bin);
      } else {
        text = await r.text();
      }
      post({ type: 'resp', id, status: r.status, body: text });
    } catch (e) {
      post({ type: 'resp', id, status: 0, error: String(e) });
    }
  };

  const universal = (id) => {
    try {
      const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
      post({ type: 'resp', id, status: 200, body: el ? el.textContent : '{}' });
    } catch (e) {
      post({ type: 'resp', id, status: 0, error: String(e) });
    }
  };

  // Fetch a tiktok.com page (same origin, with cookies) and return the JSON
  // the server embedded for hydration.
  const pagedata = async (id, path) => {
    try {
      const r = await nativeFetch.call(window, String(new URL(path, location.origin)), { credentials: 'include' });
      const html = await r.text();
      const m = html.match(/<script[^>]*id="__UNIVERSAL_DATA_FOR_REHYDRATION__"[^>]*>([\s\S]*?)<\/script>/);
      let body = '';
      if (m) {
        try { body = JSON.stringify(JSON.parse(m[1]).__DEFAULT_SCOPE__ || {}); } catch (e) {}
      }
      post({ type: 'resp', id, status: r.status, body });
    } catch (e) {
      post({ type: 'resp', id, status: 0, error: String(e) });
    }
  };

  window.__ttu = { call, universal, pagedata, state, fallbackTemplate };

  const ready = () => {
    let ctx = {};
    try {
      const el = document.getElementById('__UNIVERSAL_DATA_FOR_REHYDRATION__');
      ctx = JSON.parse(el.textContent).__DEFAULT_SCOPE__['webapp.app-context'] || {};
    } catch (e) {}
    post({
      type: 'ready',
      url: location.href,
      user: ctx.user || null,
      region: ctx.region || null,
      signer: window.fetch !== hookedFetch,
    });
  };
  if (document.readyState === 'complete') setTimeout(ready, 0);
  else window.addEventListener('load', () => setTimeout(ready, 300));
})();
