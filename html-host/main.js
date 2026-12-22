// Processo que renderiza templates HTML para o servidor.
//
// O servidor abre uma porta TCP local e inicia este processo com CASPAR_HTML_PORT.
//   servidor -> host: uma mensagem JSON por linha
//   host -> servidor: cabeçalho de 36 bytes (9 x u32 LE) + dados
//     quadro: [1, id, bytes, largura, altura, x, y, w, h] + BGRA pré-multiplicado do retângulo x,y,w,h
//     evento: [2, id, bytes, 0...] + JSON
const { app, BrowserWindow, ipcMain } = require('electron');
const net = require('net');
const path = require('path');

const FRAME = 1;
const EVENT = 2;
const WHITE_GRACE_MS = 500;
const MAX_QUEUED_BYTES = 48 * 1024 * 1024;

app.commandLine.appendSwitch('autoplay-policy', 'no-user-gesture-required');
app.commandLine.appendSwitch('allow-file-access-from-files');
app.commandLine.appendSwitch('force-device-scale-factor', '1');
app.commandLine.appendSwitch('disable-renderer-backgrounding');
app.commandLine.appendSwitch('disable-background-timer-throttling');
app.commandLine.appendSwitch('disable-backgrounding-occluded-windows');
if (process.env.CASPAR_HTML_GPU !== '1') app.disableHardwareAcceleration();
if (process.env.CASPAR_HTML_DEBUG_PORT)
  app.commandLine.appendSwitch('remote-debugging-port', process.env.CASPAR_HTML_DEBUG_PORT);
if (app.dock) app.dock.hide();

const pages = new Map();
let socket;

function send(type, id, body, ...rest) {
  if (!socket || socket.destroyed) return;
  const header = Buffer.alloc(36);
  [type, id, body.length, ...rest].forEach((v, i) => header.writeUInt32LE(v, i * 4));
  socket.cork();
  socket.write(header);
  socket.write(body);
  socket.uncork();
}

const event = (id, data) => send(EVENT, id, Buffer.from(JSON.stringify(data)));

class Page {
  constructor({ id, url, width, height, fps }) {
    this.id = id;
    this.trustWhiteAt = Infinity; // veja isWhiteGlitch()
    this.loaded = false;
    this.queue = [];
    this.pending = null; // retângulo alterado ainda não enviado
    this.image = null;
    this.win = new BrowserWindow({
      show: false,
      width,
      height,
      frame: false,
      transparent: true,
      useContentSize: true,
      enableLargerThanScreen: true,
      webPreferences: {
        offscreen: { deviceScaleFactor: 1 },
        preload: path.join(__dirname, 'preload.js'),
        contextIsolation: false,
        nodeIntegration: false,
        webSecurity: false,
        backgroundThrottling: false,
      },
    });
    this.win.setContentSize(width, height);
    const wc = this.win.webContents;
    this.wcId = wc.id;
    wc.setFrameRate(Math.min(240, Math.max(1, Math.round(fps))));
    wc.setWindowOpenHandler(() => ({ action: 'deny' }));
    wc.on('paint', (_e, dirty, image) => this.paint(dirty, image));
    wc.on('did-finish-load', () => this.onLoaded());
    wc.on('did-fail-load', (_e, code, desc, failedUrl, isMainFrame) => {
      if (isMainFrame && code !== -3) event(id, { event: 'fail', message: `${desc} (${code}) ${failedUrl}` });
    });
    wc.on('console-message', (e) =>
      event(id, { event: 'log', level: e.level, message: e.message, line: e.lineNumber, source: e.sourceId }));
    wc.on('render-process-gone', (_e, d) => event(id, { event: 'fail', message: `renderer: ${d.reason}` }));
    wc.loadURL(url).catch(() => {}); // o erro chega por did-fail-load
  }

  onLoaded() {
    this.loaded = true;
    this.trustWhiteAt = Date.now() + WHITE_GRACE_MS;
    event(this.id, { event: 'loaded' });
    for (const code of this.queue.splice(0)) this.run(code);
    this.win.webContents.invalidate();
  }

  // Antes do load o JavaScript fica na fila, como no html_producer do CasparCG.
  js(code) {
    if (this.loaded) this.run(code);
    else this.queue.push(code);
  }

  run(code) {
    // "; undefined" evita erro de clonagem quando a função do template devolve um objeto (ex.: timeline GSAP)
    this.win.webContents.executeJavaScript(`${code}\n;undefined`, true).catch(() => {
      event(this.id, { event: 'log', level: 'error', message: `Falha ao executar no template: ${code}` });
    });
  }

  reload() {
    this.trustWhiteAt = Infinity;
    this.loaded = false;
    this.win.webContents.reloadIgnoringCache();
  }

  paint(dirty, image) {
    this.image = image;
    const p = this.pending || { left: Infinity, top: Infinity, right: 0, bottom: 0 };
    this.pending = {
      left: Math.min(p.left, dirty.x),
      top: Math.min(p.top, dirty.y),
      right: Math.max(p.right, dirty.x + dirty.width),
      bottom: Math.max(p.bottom, dirty.y + dirty.height),
    };
    this.flush();
  }

  // O Chromium às vezes desenha a página recém-aberta com fundo branco opaco, antes de aplicar a
  // transparência. Um quadro todo branco nesse começo fica retido e a página é redesenhada; se
  // continuar branco depois do prazo, o branco é do próprio template.
  isWhiteGlitch(width, height) {
    if (Date.now() > this.trustWhiteAt) return false;
    const right = width - 1;
    const bottom = height - 1;
    const points = [[0, 0], [right, 0], [0, bottom], [right, bottom], [right >> 1, bottom >> 1]];
    return points.every(([x, y]) => this.image.crop({ x, y, width: 1, height: 1 }).toBitmap().every((v) => v === 255));
  }

  // Se o servidor não acompanha, acumula a área alterada em vez de enfileirar quadros.
  flush() {
    if (!this.pending || socket.writableLength > MAX_QUEUED_BYTES) return;
    const { width, height } = this.image.getSize();
    if (!width || !height) return;
    if (this.isWhiteGlitch(width, height)) {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => this.win.isDestroyed() || this.win.webContents.invalidate(), 40);
      return;
    }
    const x = Math.max(0, this.pending.left);
    const y = Math.max(0, this.pending.top);
    const w = Math.min(this.pending.right, width) - x;
    const h = Math.min(this.pending.bottom, height) - y;
    this.pending = null;
    if (w <= 0 || h <= 0) return;
    const whole = w === width && h === height;
    const area = whole ? this.image : this.image.crop({ x, y, width: w, height: h });
    send(FRAME, this.id, area.toBitmap(), width, height, x, y, w, h);
  }

  close() {
    pages.delete(this.id);
    clearTimeout(this.timer);
    if (!this.win.isDestroyed()) this.win.destroy();
  }
}

function handle(msg) {
  if (msg.cmd === 'create') {
    pages.set(msg.id, new Page(msg));
    return;
  }
  const page = pages.get(msg.id);
  if (!page) return;
  if (msg.cmd === 'js') page.js(msg.code);
  else if (msg.cmd === 'reload') page.reload();
  else if (msg.cmd === 'close') page.close();
}

ipcMain.on('caspar-remove', (e) => {
  for (const page of pages.values()) {
    if (page.wcId !== e.sender.id) continue;
    event(page.id, { event: 'removed' });
    setImmediate(() => page.close());
    return;
  }
});

// Sem isto o Electron abre uma caixa de diálogo e para de responder.
process.on('uncaughtException', (err) =>
  event(0, { event: 'log', level: 'error', message: `html-host: ${(err && err.stack) || err}` }));

app.on('window-all-closed', () => {}); // continua vivo sem templates abertos

app.whenReady().then(() => {
  socket = net.connect({ host: '127.0.0.1', port: Number(process.env.CASPAR_HTML_PORT) });
  socket.setNoDelay(true);
  let buffered = '';
  socket.setEncoding('utf8');
  socket.on('data', (chunk) => {
    buffered += chunk;
    let end;
    while ((end = buffered.indexOf('\n')) >= 0) {
      const line = buffered.slice(0, end);
      buffered = buffered.slice(end + 1);
      try {
        handle(JSON.parse(line));
      } catch (err) {
        event(0, { event: 'log', level: 'error', message: String((err && err.stack) || err) });
      }
    }
  });
  socket.on('drain', () => pages.forEach((p) => p.flush()));
  socket.on('error', () => app.exit(0));
  socket.on('close', () => app.exit(0)); // o servidor saiu
});
