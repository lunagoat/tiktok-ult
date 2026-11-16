// Runs in the page's own world before any page script (contextIsolation is
// off for this trusted, single-site helper): provides the host channel and
// loads the shared inject script.
const { ipcRenderer } = require('electron');
const fs = require('fs');
const path = require('path');

if (process.env.TTU_NOINJECT) return;
window.ipc = { postMessage: (s) => ipcRenderer.send('ttu', String(s)) };
try {
  const candidates = [
    path.join(__dirname, 'inject.js'),
    path.join(__dirname, '..', 'bridge', 'src', 'inject.js'),
  ];
  const file = candidates.find((f) => fs.existsSync(f));
  // eslint-disable-next-line no-new-func
  new Function(fs.readFileSync(file, 'utf8'))();
} catch (e) {
  ipcRenderer.send('ttu', JSON.stringify({ type: 'error', error: 'inject failed: ' + e }));
}
