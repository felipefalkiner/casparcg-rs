// Teste de ponta a ponta: sobe o servidor, manda comandos AMCP e confere os pixels do PRINT.
//
//   cargo build --release && node scripts/smoke-test.mjs [executável]
//
// Precisa do ffmpeg e do Electron (npm run setup em html-host). Não abre janelas.
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import dgram from 'node:dgram';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const suffix = process.platform === 'win32' ? '.exe' : '';
const exe = path.resolve(process.argv[2] ?? path.join(root, `target/release/casparcg-rs${suffix}`));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'casparcg-rs-'));
const [W, H] = [1280, 720];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () => new Promise((r) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => r(port)); });
});

const ffmpeg = (...args) => execFileSync('ffmpeg', ['-v', 'error', '-y', ...args], { cwd: path.join(dir, 'media') });

fs.mkdirSync(path.join(dir, 'media/Sub Pasta'), { recursive: true });
fs.mkdirSync(path.join(dir, 'template'));
ffmpeg('-f', 'lavfi', '-i', 'color=red:s=640x360:r=25:d=2', '-f', 'lavfi', '-i', 'sine=440:d=2', '-c:v', 'libx264',
  '-pix_fmt', 'yuv420p', '-c:a', 'aac', 'Sub Pasta/Vermelho.mp4');
// Metade transparente, em ProRes 4444.
ffmpeg('-f', 'lavfi', '-i', 'color=0x00FF00@0.5:s=640x360:r=25:d=2,format=yuva444p10le', '-c:v', 'prores_ks',
  '-profile:v', '4444', 'alpha.mov');
// O brilho é o número do quadro, para conferir SEEK, LOOP e LENGTH.
ffmpeg('-f', 'lavfi', '-i', "nullsrc=s=64x64:r=50:d=2,format=gray,geq=lum='2*N'", '-c:v', 'ffv1', 'contador.mkv');
ffmpeg('-f', 'lavfi', '-i', 'color=blue:s=320x180', '-frames:v', '1', 'azul.png');
fs.writeFileSync(path.join(dir, 'template/teste.html'), `<body style="margin:0"><div id=a
  style="position:absolute;left:0;top:0;width:200px;height:200px"></div><script>
  const cor = (c) => a.style.background = c;
  function update(d) { window.dados = JSON.parse(d); }
  function play() { cor(dados.cor); }
  function stop() { cor('transparent'); }
  function next() { cor('rgb(0,0,255)'); }
  function troca(c) { cor(c); }
</script>`);
// O branco é do próprio template, não o quadro branco espúrio que o Chromium às vezes desenha ao abrir.
fs.writeFileSync(path.join(dir, 'template/branco.html'), '<body style="background:#fff">');
fs.writeFileSync(path.join(dir, 'template/vazio.html'), '<body><p>');

const [port, oscPort] = [await freePort(), await freePort()];
fs.writeFileSync(path.join(dir, 'casparcg.config'), `<configuration>
  <video-modes><video-mode><id>telao</id><width>2520</width><height>840</height><time-scale>30000</time-scale>
    <duration>1000</duration><cadence>1600</cadence></video-mode></video-modes>
  <channels><channel><video-mode>720p5000</video-mode></channel>
    <channel><video-mode>telao</video-mode></channel></channels>
  <controllers><tcp><port>${port}</port></tcp></controllers>
  <osc><default-port>${oscPort}</default-port></osc>
</configuration>`);

let osc = '';
const udp = dgram.createSocket('udp4').on('message', (m) => { osc += m.toString('latin1'); if (osc.length > 1e6) osc = ''; });
await new Promise((r) => udp.bind(oscPort, r));

const log = [];
const server = spawn(exe, ['--no-gui', path.join(dir, 'casparcg.config')], { stdio: ['ignore', 'pipe', 'pipe'] });
for (const s of [server.stdout, server.stderr]) s.setEncoding('utf8').on('data', (d) => log.push(d));

let socket;
for (let i = 0; !socket; i++) {
  if (i > 100) throw new Error('o servidor não abriu a porta\n' + log.join(''));
  await sleep(100);
  socket = await new Promise((r) => { const s = net.connect(port, '127.0.0.1', () => r(s)).on('error', () => r(null)); });
}
let received = '';
socket.setEncoding('utf8').on('data', (d) => { received += d; });

// Usa REQ/PING para saber onde a resposta termina.
let seq = 0;
async function send(command) {
  const mark = `fim${++seq}`;
  received = '';
  socket.write(`${command}\r\nPING ${mark}\r\n`);
  for (let i = 0; !received.includes(`PONG ${mark}`); i++) {
    if (i > 2000) throw new Error(`sem resposta: ${command}\n${log.slice(-10).join('')}`);
    await sleep(5);
  }
  return received.slice(0, received.indexOf(`PONG ${mark}`));
}

async function pixel(x, y, channel = 1) {
  await send(`PRINT ${channel} foto`);
  const raw = execFileSync('ffmpeg', ['-v', 'error', '-i', path.join(dir, 'media/foto.png'), '-vf',
    `crop=1:1:${x}:${y}`, '-pix_fmt', 'rgba', '-f', 'rawvideo', '-']);
  return [...raw];
}
const near = (a, b, tolerance = 4) => a.every((v, i) => Math.abs(v - b[i]) <= tolerance);

let failures = 0;
function check(name, passed, detail = '') {
  if (!passed) failures++;
  console.log(`${passed ? 'ok    ' : 'FALHOU'} ${name}${passed ? '' : `: ${detail}`}`);
}
async function reply(command, expected) {
  const r = await send(command);
  check(command.slice(0, 70), r.startsWith(expected), JSON.stringify(r));
  return r;
}
/** Espera o pixel chegar à cor (o template e o vídeo levam alguns quadros para abrir). */
async function shows(name, [x, y, channel], color, timeout = 3000) {
  const end = Date.now() + timeout;
  let p;
  do { p = await pixel(x, y, channel); } while (!near(p, color) && Date.now() < end);
  check(name, near(p, color), `esperado ${color}, veio ${p}`);
}

const mid = [W / 2, H / 2];
try {
  await reply('VERSION', '201 VERSION OK\r\n2.5');
  await reply('INFO', '200 INFO OK\r\n1 720p5000 PLAYING\r\n2 telao PLAYING\r\n');
  await reply('NADA', '400 ERROR\r\nNADA');
  await reply('PLAY 1-10 nao_existe', '404 PLAY FAILED');
  await reply('PLAY 9-10 RED', '400 ERROR');
  await reply('MIXER 1-10 CHROMA GREEN', '600 ');
  await shows('canal vazio é transparente', mid, [0, 0, 0, 0]);

  console.log('\n— vídeo');
  await reply('PLAY 1-10 "SUB PASTA/VERMELHO" LOOP', '202 PLAY OK');
  await shows('vídeo no ar', mid, [254, 0, 0, 255]);
  await sleep(2500);
  await shows('continua depois do loop', mid, [254, 0, 0, 255]);
  await reply('PLAY 1-11 ALPHA', '202 PLAY OK');
  await shows('alpha do ProRes 4444 sobre o vídeo', mid, [127, 127, 0, 255]);
  await reply('CLEAR 1-10', '202 CLEAR OK');
  await shows('sem o fundo, só a metade transparente', mid, [0, 255, 0, 128]);
  await reply('CLEAR 1', '202 CLEAR OK');
  await reply('PLAY 1-10 AZUL', '202 PLAY OK');
  await shows('imagem estática', mid, [0, 0, 254, 255]);

  await reply('LOAD 1-10 CONTADOR SEEK 30', '202 LOAD OK');
  await shows('LOAD para no quadro do SEEK', mid, [60, 60, 60, 255]);
  await sleep(200);
  await shows('e continua parado', mid, [60, 60, 60, 255]);
  await reply('PLAY 1-10 CONTADOR SEEK 10 LENGTH 20', '202 PLAY OK');
  await sleep(1500);
  await shows('LENGTH termina no quadro certo', mid, [58, 58, 58, 255]);
  await reply('CALL 1-10 SEEK 5', '201 CALL OK\r\n5');
  await reply('PAUSE 1-10', '202 PAUSE OK');
  await reply('PLAY 1-10 CONTADOR IN 40 LENGTH 5 LOOP', '202 PLAY OK');
  await sleep(1000);
  const seen = new Set();
  for (let i = 0; i < 12; i++) seen.add((await pixel(...mid))[0]);
  check('loop curto fica no trecho', [...seen].every((v) => v >= 79 && v <= 89) && seen.size > 1, [...seen].join());

  await send('PLAY 1-10 CONTADOR SEEK 80');
  await reply('LOADBG 1-10 GREEN AUTO', '202 LOADBG OK');
  await shows('AUTO entra no fim do clipe', mid, [0, 255, 0, 255]);

  console.log('\n— mixer e transições');
  await send('PLAY 1-10 RED');
  await reply('MIXER 1-10 FILL 0.5 0 0.5 1', '202 MIXER OK');
  await reply('MIXER 1-10 FILL', '201 MIXER OK\r\n0.5 0 0.5 1');
  await shows('FILL deixa a esquerda vazia', [W / 4, H / 2], [0, 0, 0, 0]);
  await shows('e preenche a direita', [W * 3 / 4, H / 2], [255, 0, 0, 255]);
  await reply('MIXER 1 CLEAR', '202 MIXER OK');
  await reply('PLAY 1-10 BLUE MIX 50', '202 PLAY OK');
  await sleep(400);
  const m = await pixel(...mid);
  check('MIX passa pelo meio sem escurecer', m[0] > 5 && m[2] > 5 && m[0] + m[2] > 245 && m[3] >= 253, m.join());
  await shows('MIX termina no novo', mid, [0, 0, 255, 255]);
  await send('BEGIN');
  await send('PLAY 1-10 GREEN');
  await send('MIXER 1-10 OPACITY 0.5');
  await reply('COMMIT', '202 COMMIT OK');
  await shows('lote aplicado', mid, [0, 255, 0, 128]);
  await send('MIXER 1 CLEAR');
  await send('CLEAR 1');

  console.log('\n— templates');
  const spot = [100, 100];
  await reply('CG 1-20 STOP 1', '403 CG STOP FAILED');
  await reply('CG 1-20 ADD 1 nao_existe 1', '404 CG ADD FAILED');
  await reply('CG 1-20 ADD 1 TESTE 0 "{\\"cor\\":\\"rgba(255,0,0,0.5)\\"}"', '202 CG OK');
  await sleep(1500);
  await shows('ADD sem play não mostra nada', spot, [0, 0, 0, 0]);
  await reply('CG 1-20 PLAY 1', '202 CG OK');
  await shows('PLAY com alpha', spot, [255, 0, 0, 128]);
  await shows('fora do template é transparente', mid, [0, 0, 0, 0]);
  await reply('CG 1-20 NEXT 1', '202 CG OK');
  await shows('NEXT', spot, [0, 0, 255, 255]);
  await reply('CG 1-20 INVOKE 1 "troca(\'rgb(0,255,0)\')"', '201 CG OK');
  await shows('INVOKE', spot, [0, 255, 0, 255]);
  await send('DATA STORE cores "{\\"cor\\":\\"rgb(255,255,0)\\"}"');
  await reply('DATA RETRIEVE cores', '201 DATA RETRIEVE OK\r\n{"cor"');
  await send('CG 1-20 UPDATE 1 cores');
  await send('CG 1-20 PLAY 1');
  await shows('UPDATE com dados salvos', spot, [255, 255, 0, 255]);
  await send('PLAY 1-10 RED');
  await shows('template sobre a camada de baixo', mid, [255, 0, 0, 255]);
  await reply('CG 1-20 REMOVE 1', '202 CG OK');

  console.log('\n— modo de vídeo próprio (2520x840)');
  await reply('MIXER 2-21 FILL 0.5 0 1 1', '202 MIXER OK');
  await reply('CG 2-21 ADD 1 BRANCO 1', '202 CG OK');
  await shows('template branco aparece na metade direita', [2519, 839, 2], [255, 255, 255, 255]);
  await shows('começa no pixel exato', [1260, 0, 2], [255, 255, 255, 255]);
  await shows('e não invade a esquerda', [1259, 400, 2], [0, 0, 0, 0]);
  await reply('CLEAR 2', '202 CLEAR OK');
  const vazados = [];
  for (let i = 0; i < 6; i++) {
    await send('CG 2-20 ADD 1 VAZIO 1');
    for (let j = 0; j < 4; j++) vazados.push((await pixel(5, 5, 2))[3]);
    await send('CLEAR 2');
  }
  check('template transparente nunca pisca branco ao abrir', vazados.every((a) => a === 0), vazados.join());
  await shows('REMOVE', spot, [255, 0, 0, 255]);

  console.log('\n— consultas');
  const cls = await reply('CLS', '200 CLS OK\r\n');
  check('CLS lista os clipes', /"SUB PASTA\/VERMELHO" {2}MOVIE {2}\d+ \d{14} 50 1\/25\r\n/.test(cls), cls);
  check('TLS', (await send('TLS')).includes('"TESTE"'));
  check('INFO em XML', (await send('INFO 1')).includes('<layer_10>'));
  await send('PLAY 1-10 CONTADOR LOOP');
  await sleep(500);
  check('OSC', osc.includes('/channel/1/stage/layer/10/foreground/file/time'), osc.slice(0, 200));
} catch (e) {
  failures++;
  console.error(e);
}

const exited = new Promise((r) => server.on('exit', r));
socket.write('KILL\r\n');
await Promise.race([exited, sleep(3000)]);
server.kill();
socket.destroy();
udp.close();
await sleep(300);
fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
if (failures) console.log('\nLog do servidor:\n' + log.join('').split('\n').slice(-40).join('\n'));
console.log(failures ? `\n${failures} falha(s)` : '\nTudo certo.');
process.exit(failures ? 1 : 0);
