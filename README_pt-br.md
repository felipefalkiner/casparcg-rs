# casparcg-rs

[English](README.md)

Servidor de **testes** em Rust que fala o protocolo AMCP do CasparCG e roda no macOS. Toca vídeos,
templates HTML via `CG`, mostra o canal em uma janela e transmite por NDI.

Não é para uso no ar. A validação final de um template deve ser feita no CasparCG de verdade.

## Instalação no Mac

Precisa do [Homebrew](https://brew.sh). O script instala Rust, FFmpeg e Node, se faltarem, e compila:

```sh
./scripts/setup-mac.sh
node scripts/smoke-test.mjs      # confere a instalação (cerca de um minuto)
./target/release/casparcg-rs     # usa o casparcg.config da pasta atual
```

Para o NDI: `brew install --cask libndi`. Sem ele o servidor avisa e segue com as outras saídas.

Na primeira execução o macOS pode pedir permissão para conexões de rede; ela é necessária para o NDI
e para clientes em outras máquinas.

## Uso

Vídeos e imagens vão em `media/`, templates em `template/`. Qualquer cliente AMCP serve, inclusive o
CasparCG Client, na porta 5250. Pelo terminal:

```
$ nc localhost 5250
PLAY 1-10 MEUVIDEO LOOP
CG 1-20 ADD 1 exemplo 1 "{\"nome\":\"Ana Souza\",\"cargo\":\"Repórter\"}"
CG 1-20 UPDATE 1 "{\"nome\":\"Outro nome\"}"
CG 1-20 STOP 1
```

Na janela, `F` alterna a tela cheia e `Esc` sai dela. O `console.log` dos templates aparece no log do
servidor. Para usar o DevTools, defina `<html><remote-debugging-port>9222</remote-debugging-port></html>`
e abra `chrome://inspect` no Chrome.

A AMCP não tem senha, como no original: use em uma rede confiável.

### Usar a configuração de um CasparCG existente

O formato do `casparcg.config` é o mesmo, inclusive os modos próprios em `<video-modes>`. Copie as pastas
`template/` e `media/` para cá e indique o arquivo:

```sh
./target/release/casparcg-rs casparcg.laic27.config   # 3 canais de 5040x1680 a 30 fps
```

## O que funciona

| Área | Comandos |
|---|---|
| Reprodução | `LOAD` `LOADBG` `PLAY` `PAUSE` `RESUME` `STOP` `CLEAR` `CALL` `CALLBG` `SWAP` |
| Parâmetros | `LOOP` `SEEK` `IN` `OUT` `LENGTH` `AUTO` `VF` `AF` `SCALE_MODE` `CLEAR_ON_404` |
| Transições | `CUT` `MIX` `PUSH` `SLIDE` `WIPE` `FADECUT` `CUTFADE` `VFADE`, com os tweens do original |
| Templates | `CG ADD` `PLAY` `STOP` `NEXT` `UPDATE` `INVOKE` `REMOVE` `CLEAR`, e `PLAY 1-10 [HTML] url` |
| Mixer | `FILL` `CLIP` `CROP` `ANCHOR` `ROTATION` `PERSPECTIVE` `OPACITY` `BLEND` `KEYER` `INVERT` `BRIGHTNESS` `SATURATION` `CONTRAST` `LEVELS` `VOLUME` `MASTERVOLUME` `GRID` `CLEAR`, com `DEFER`/`COMMIT` |
| Saídas | `ADD`/`REMOVE` de `SCREEN`, `NDI` e `AUDIO`; `PRINT` |
| Outros | `BEGIN`/`COMMIT`/`DISCARD`, `REQ`, `DATA`, `CLS`, `CINF`, `TLS`, `INFO`, `SET MODE`, OSC |

## Diferenças em relação ao CasparCG

- **O som dos templates HTML** toca direto no dispositivo padrão do sistema: não passa pelo mixer nem pelo NDI.
- Áudio só em estéreo e vídeo em 8 bits.
- Modos entrelaçados (`1080i5000`) rodam em progressivo na taxa de campos.
- Os templates usam o Chromium do Electron, cuja versão pode ser mais nova que a do seu CasparCG.
- `CLS` e `CINF` são respondidos pelo próprio servidor, sem o media-scanner. Não há miniaturas.
- Não existem: Flash, Decklink, `route://`, entrada NDI, `STING`, chroma key, correção de cor
  (`LIFT`, `CDL`...), `LOCK`, `APPLY` e gravação em arquivo. Os comandos não suportados respondem
  `600` ou `404`, nunca `OK`.

## Como é por dentro

- `src/channel.rs`: relógio do canal; `src/stage.rs`: camadas; `src/compositor.rs`: composição na CPU
  (o original exige OpenGL 4.5, que o macOS não tem).
- `src/ffmpeg.rs`: um processo FFmpeg por clipe, com vídeo por pipe e áudio por socket local.
- `src/html.rs` e `html-host/`: um processo Electron renderiza os templates fora da tela, com alpha.
- `src/amcp.rs`: protocolo. `src/ndi.rs`, `src/screen.rs`, `src/audio.rs`: saídas.

## Licença

GPLv3 ou posterior, como o [CasparCG Server](https://github.com/CasparCG/server), em cujo comportamento
este projeto se baseia. NDI® é marca registrada da Vizrt NDI AB.
