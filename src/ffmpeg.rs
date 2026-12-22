//! Reprodução de vídeo e áudio por um processo FFmpeg.
//!
//! O FFmpeg entrega os quadros já no tamanho e na taxa do canal: vídeo BGRA pela saída padrão e
//! áudio estéreo float por um socket local. O loop abre o próximo processo antes do fim do atual,
//! então a emenda não tem buraco.

use crate::amcp::AmcpError;
use crate::format::Format;
use crate::frame::{DrawFrame, Image, CHANNELS};
use crate::params;
use crate::producer::{Producer, ScaleMode};
use crate::state::State;
use crate::SAMPLE_RATE;
use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver, TryRecvError};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const VIDEO_QUEUE: usize = 8;
/// Quanto áudio pode acumular antes de segurar o FFmpeg.
const MAX_AUDIO: usize = SAMPLE_RATE as usize * CHANNELS * 5;

/// Localiza `ffmpeg`/`ffprobe`. Um app aberto fora do terminal não tem o Homebrew no PATH.
pub fn tool(name: &str) -> PathBuf {
    if let Some(dir) = std::env::var_os("CASPAR_FFMPEG_DIR") {
        return PathBuf::from(dir).join(name);
    }
    let candidates = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];
    let in_path = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()));
    if !in_path {
        if let Some(p) = candidates.iter().map(|d| PathBuf::from(d).join(name)).find(|p| p.is_file()) {
            return p;
        }
    }
    PathBuf::from(name)
}

#[derive(Clone, Debug, Default)]
pub struct MediaInfo {
    pub has_video: bool,
    pub has_audio: bool,
    pub width: u32,
    pub height: u32,
    /// Taxa de quadros (numerador, denominador).
    pub rate: (u32, u32),
    /// Segundos. Ausente em transmissões ao vivo.
    pub duration: Option<f64>,
    codec: String,
    interlaced: bool,
    has_alpha: bool,
    color_tagged: bool,
}

pub fn probe(path: &str) -> Result<MediaInfo> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json", "-i", path])
        .stdin(Stdio::null())
        .output()
        .context("não foi possível executar o ffprobe (no Mac: brew install ffmpeg)")?;
    if !out.status.success() {
        bail!("ffprobe: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let mut info = MediaInfo::default();
    let number = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
    let empty = Vec::new();
    for s in json["streams"].as_array().unwrap_or(&empty) {
        let cover = s["disposition"]["attached_pic"] == 1;
        match s["codec_type"].as_str() {
            Some("video") if !info.has_video && !cover => {
                info.has_video = true;
                info.width = s["width"].as_u64().unwrap_or(0) as u32;
                info.height = s["height"].as_u64().unwrap_or(0) as u32;
                info.codec = s["codec_name"].as_str().unwrap_or("").to_string();
                info.interlaced = matches!(s["field_order"].as_str(), Some("tt" | "bb" | "tb" | "bt"));
                let pix = s["pix_fmt"].as_str().unwrap_or("");
                let alpha_tag = s["tags"].as_object().is_some_and(|t| {
                    t.iter().any(|(k, v)| k.eq_ignore_ascii_case("alpha_mode") && v == "1")
                });
                info.has_alpha = alpha_tag
                    || ["yuva", "rgba", "bgra", "argb", "abgr", "gbrap", "ya", "pal8"].iter().any(|p| pix.starts_with(p));
                info.color_tagged = !matches!(s["color_space"].as_str(), None | Some("unknown" | "reserved"));
                for key in ["avg_frame_rate", "r_frame_rate"] {
                    if let Some((n, d)) = s[key].as_str().and_then(|r| r.split_once('/')) {
                        let r = (n.parse().unwrap_or(0), d.parse().unwrap_or(0));
                        if r.0 > 0 && r.1 > 0 {
                            info.rate = r;
                            break;
                        }
                    }
                }
                info.duration = number(&s["duration"]);
            }
            Some("audio") => info.has_audio = true,
            _ => {}
        }
    }
    if !info.has_video && !info.has_audio {
        bail!("o arquivo não tem vídeo nem áudio");
    }
    info.duration = info.duration.or_else(|| number(&json["format"]["duration"]));
    Ok(info)
}

#[derive(Default)]
struct AudioBuffer {
    samples: Mutex<VecDeque<f32>>,
    eof: AtomicBool,
}

struct Decoder {
    child: Child,
    video: Option<Receiver<Arc<Image>>>,
    audio: Option<Arc<AudioBuffer>>,
    /// Silêncio inserido por atraso do áudio, a descontar quando ele chegar.
    audio_debt: usize,
    closed: Arc<AtomicBool>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        self.video = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum Pulled {
    Frame(DrawFrame),
    NotYet,
    End,
}

/// O que não muda entre um processo e outro do mesmo clipe.
struct Source {
    path: String,
    info: MediaInfo,
    format: Format,
    video_filter: String,
    audio_filter: String,
}

impl Source {
    /// Abre a partir do quadro `from` (na taxa do canal), até `end`.
    fn open(&self, from: u64, end: Option<u64>) -> Result<Decoder> {
        let fps = self.format.fps();
        let mut cmd = Command::new(tool("ffmpeg"));
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
        if from > 0 {
            cmd.args(["-ss", &format!("{:.6}", from as f64 / fps)]);
        }
        if let Some(end) = end {
            cmd.args(["-t", &format!("{:.6}", end.saturating_sub(from) as f64 / fps)]);
        }
        if self.info.has_alpha {
            // Os decodificadores nativos de VP8/VP9 ignoram o alpha.
            match self.info.codec.as_str() {
                "vp9" => drop(cmd.args(["-c:v", "libvpx-vp9"])),
                "vp8" => drop(cmd.args(["-c:v", "libvpx"])),
                _ => {}
            }
        }
        cmd.args(["-i", &self.path]);
        if self.info.has_video {
            cmd.args(["-map", "0:V:0", "-vf", &self.video_filter]);
            cmd.args(["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
        }
        let listener = if self.info.has_audio {
            let l = TcpListener::bind("127.0.0.1:0")?;
            l.set_nonblocking(true)?;
            cmd.args(["-map", "0:a:0", "-af", &self.audio_filter, "-ac", "2", "-ar", &SAMPLE_RATE.to_string()]);
            cmd.args(["-f", "f32le", &format!("tcp://{}", l.local_addr()?)]);
            Some(l)
        } else {
            None
        };
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("não foi possível executar o ffmpeg (no Mac: brew install ffmpeg)")?;

        let closed = Arc::new(AtomicBool::new(false));
        let stderr = child.stderr.take().unwrap();
        let (path, quiet) = (self.path.clone(), closed.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()).take(20) {
                if !quiet.load(Ordering::Relaxed) {
                    crate::log!("ffmpeg [{path}]: {line}");
                }
            }
        });

        let mut stdout = child.stdout.take().unwrap();
        let video = self.info.has_video.then(|| {
            let (tx, rx) = bounded(VIDEO_QUEUE);
            let (w, h, alpha) = (self.format.width, self.format.height, self.info.has_alpha);
            // Só é opaco se nada puder ter introduzido alpha (tarja transparente do FIT, por exemplo).
            let opaque = !alpha && !self.video_filter.contains("pad=");
            std::thread::spawn(move || loop {
                let mut img = Image::uninit(w, h);
                if stdout.read_exact(&mut img.data).is_err() {
                    return;
                }
                img.opaque = opaque;
                if alpha {
                    img.premultiply();
                }
                if tx.send(Arc::new(img)).is_err() {
                    return;
                }
            });
            rx
        });

        let audio = listener.map(|l| {
            let buffer = Arc::new(AudioBuffer::default());
            let (buf, closed, video) = (buffer.clone(), closed.clone(), video.clone());
            std::thread::spawn(move || {
                read_audio(l, &buf, &closed, video);
                buf.eof.store(true, Ordering::Release);
            });
            buffer
        });
        Ok(Decoder { child, video, audio, audio_debt: 0, closed })
    }
}

fn read_audio(l: TcpListener, buf: &AudioBuffer, closed: &AtomicBool, video: Option<Receiver<Arc<Image>>>) {
    let mut waited = 0;
    let mut stream = loop {
        match l.accept() {
            Ok((s, _)) => break s,
            Err(_) if closed.load(Ordering::Relaxed) || waited > 30_000 => return,
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
        waited += 2;
    };
    let _ = stream.set_nonblocking(false);
    let mut bytes = vec![0u8; 16 * 1024];
    let mut len = 0;
    loop {
        match stream.read(&mut bytes[len..]) {
            Ok(0) | Err(_) => return,
            Ok(n) => len += n,
        }
        let whole = len / 4 * 4;
        buf.samples
            .lock()
            .unwrap()
            .extend(bytes[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        bytes.copy_within(whole..len, 0);
        len -= whole;
        // Com a fila de vídeo vazia não dá para segurar o áudio: o FFmpeg pode estar parado nele.
        while buf.samples.lock().unwrap().len() > MAX_AUDIO && video.as_ref().is_none_or(|v| !v.is_empty()) {
            if closed.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Decoder {
    fn is_ready(&self) -> bool {
        let audio_ok = self.audio.as_ref().is_none_or(|a| {
            a.eof.load(Ordering::Acquire) || a.samples.lock().unwrap().len() >= SAMPLE_RATE as usize * CHANNELS / 25
        });
        match &self.video {
            Some(v) => v.is_full() || (!v.is_empty() && audio_ok),
            None => audio_ok,
        }
    }

    fn pull(&mut self, samples: usize) -> Pulled {
        let want = samples * CHANNELS;
        let mut audio = Vec::new();
        if let Some(a) = &self.audio {
            let eof = a.eof.load(Ordering::Acquire);
            let mut buf = a.samples.lock().unwrap();
            let drop = self.audio_debt.min(buf.len());
            buf.drain(..drop);
            self.audio_debt -= drop;
            if buf.len() < want && !eof {
                // Se a fila de vídeo está cheia o áudio não vem mais (trilha mais curta que a imagem).
                if self.video.as_ref().is_none_or(|v| !v.is_full()) {
                    return Pulled::NotYet;
                }
                self.audio_debt += want - buf.len();
            }
            if self.video.is_none() && eof && buf.is_empty() {
                return Pulled::End;
            }
            let n = want.min(buf.len());
            // Só consome o áudio se houver imagem para acompanhar.
            if self.video.as_ref().is_none_or(|v| !v.is_empty()) {
                audio.extend(buf.drain(..n));
                audio.resize(want, 0.0);
            }
        }
        let Some(video) = &self.video else {
            return Pulled::Frame(DrawFrame { items: Vec::new(), audio });
        };
        match video.try_recv() {
            Ok(img) => {
                let mut f = DrawFrame::image(img);
                f.audio = audio;
                Pulled::Frame(f)
            }
            Err(TryRecvError::Empty) => Pulled::NotYet,
            Err(TryRecvError::Disconnected) => Pulled::End,
        }
    }
}

pub struct FfmpegProducer {
    name: String,
    source: Source,
    decoder: Option<Decoder>,
    /// Início do próximo loop, já decodificando.
    next: Option<Decoder>,
    /// Quadro mostrado e o que já saiu do decodificador mas ainda não foi ao ar.
    shown: DrawFrame,
    peeked: Option<DrawFrame>,
    /// Próximo quadro a entregar, contado do início do arquivo.
    pos: u64,
    start: u64,
    end: Option<u64>,
    /// Até onde o processo atual foi mandado decodificar.
    decoder_end: Option<u64>,
    total: Option<u64>,
    looping: bool,
    fresh: bool,
}

impl FfmpegProducer {
    pub fn open(name: &str, path: &str, p: &[String], format: &Format) -> Result<FfmpegProducer> {
        let info = probe(path)?;
        let number = |key: &str| -> Result<Option<u64>> {
            params::get(p, key).map(|v| v.parse().with_context(|| format!("{key} inválido: {v}"))).transpose()
        };
        let seek = number("SEEK")?;
        let start = number("IN")?.or(seek).unwrap_or(0);
        let end = match number("OUT")? {
            Some(out) => Some(out),
            None => number("LENGTH")?.map(|l| start + l),
        };
        let total = info.duration.map(|d| (d * format.fps()).round() as u64);
        let source = Source {
            video_filter: video_filter(&info, format, p),
            audio_filter: audio_filter(p),
            path: path.to_string(),
            info,
            format: format.clone(),
        };
        let mut producer = FfmpegProducer {
            name: name.to_string(),
            source,
            decoder: None,
            next: None,
            shown: DrawFrame::default(),
            peeked: None,
            pos: 0,
            start,
            end,
            decoder_end: None,
            total,
            looping: params::has(p, "LOOP"),
            fresh: true,
        };
        producer.seek(seek.unwrap_or(start))?;
        Ok(producer)
    }

    fn seek(&mut self, pos: u64) -> Result<()> {
        self.decoder = None;
        self.next = None;
        self.peeked = None;
        let pos = self.limit().map_or(pos, |l| pos.min(l.saturating_sub(1)));
        self.decoder = Some(self.source.open(pos, self.end)?);
        self.decoder_end = self.end;
        self.pos = pos;
        self.fresh = true;
        Ok(())
    }

    /// Primeiro quadro depois do fim do trecho.
    fn limit(&self) -> Option<u64> {
        match (self.end, self.total) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn length(&self) -> Option<u64> {
        self.limit().map(|l| l.saturating_sub(self.start))
    }

    fn prepare_loop(&mut self) {
        let near_end = self.limit().is_none_or(|l| l.saturating_sub(self.pos) < 100);
        if self.looping && self.next.is_none() && near_end {
            match self.source.open(self.start, self.end) {
                Ok(d) => self.next = Some(d),
                Err(e) => {
                    crate::log!("erro: loop de {}: {e:#}", self.name);
                    self.looping = false;
                }
            }
        }
    }

    fn pull(&mut self, samples: usize) -> Option<DrawFrame> {
        if self.end.is_some_and(|e| self.pos >= e) {
            self.decoder = None;
        }
        self.prepare_loop();
        let result = self.decoder.as_mut().map_or(Pulled::End, |d| d.pull(samples));
        match result {
            Pulled::Frame(f) => Some(f),
            Pulled::NotYet => None,
            Pulled::End => {
                self.decoder = None;
                if !self.looping || !self.next.as_ref().is_some_and(|n| n.is_ready()) {
                    return None;
                }
                self.decoder = self.next.take();
                self.decoder_end = self.end;
                self.pos = self.start;
                match self.decoder.as_mut()?.pull(samples) {
                    Pulled::Frame(f) => Some(f),
                    _ => None,
                }
            }
        }
    }

    /// Reabre o arquivo se o trecho pedido passou a ir além do que está sendo decodificado.
    fn range_changed(&mut self) -> Result<()> {
        self.next = None;
        let shrunk = self.decoder_end.is_none() || self.end.is_some_and(|e| self.decoder_end.is_some_and(|d| e <= d));
        if !shrunk || self.end.is_some_and(|e| self.pos >= e) {
            let shown = std::mem::take(&mut self.shown);
            self.seek(self.pos)?;
            self.shown = shown;
            self.fresh = false;
        }
        Ok(())
    }
}

impl Producer for FfmpegProducer {
    fn name(&self) -> &'static str {
        "ffmpeg"
    }

    fn receive(&mut self, samples: usize) -> Option<DrawFrame> {
        let mut frame = match self.peeked.take() {
            Some(f) => f,
            None => self.pull(samples)?,
        };
        if !frame.audio.is_empty() {
            frame.audio.resize(samples * CHANNELS, 0.0);
        }
        self.pos += 1;
        self.fresh = false;
        self.shown = frame.clone().without_audio();
        Some(frame)
    }

    fn last_frame(&mut self) -> DrawFrame {
        // Depois de um LOAD ou SEEK com a camada parada, mostra o primeiro quadro sem consumi-lo.
        if self.fresh {
            if self.peeked.is_none() {
                self.peeked = self.pull(self.source.format.samples_for_frame(0));
            }
            if let Some(f) = &self.peeked {
                self.shown = f.clone().without_audio();
                self.fresh = false;
            }
        }
        self.shown.clone()
    }

    fn is_ready(&mut self) -> bool {
        self.peeked.is_some() || !self.fresh || self.decoder.as_ref().is_some_and(|d| d.is_ready())
    }

    fn frame_number(&self) -> u64 {
        self.pos.saturating_sub(self.start + 1)
    }

    fn frame_count(&self) -> u64 {
        if self.looping {
            return u64::MAX;
        }
        // Sem quadros restantes o arquivo acabou, mesmo que a duração anunciada fosse maior.
        if self.decoder.is_none() && self.peeked.is_none() {
            return self.pos.saturating_sub(self.start);
        }
        self.length().unwrap_or(u64::MAX)
    }

    fn call(&mut self, p: &[String]) -> Result<String, AmcpError> {
        let value = p.get(1).map(String::as_str);
        let number = || -> Result<Option<u64>, AmcpError> {
            value.map(|v| v.parse().map_err(|_| AmcpError::BadParameter)).transpose()
        };
        let failed = |e: anyhow::Error| {
            crate::log!("erro: {e:#}");
            AmcpError::Failed
        };
        let length = self.length().unwrap_or(0);
        match p.first().map(|c| c.to_uppercase()).as_deref() {
            Some("LOOP") => {
                if let Some(v) = value {
                    self.looping = matches!(v, "1") || v.eq_ignore_ascii_case("true");
                    if !self.looping {
                        self.next = None;
                    }
                }
                Ok((self.looping as u8).to_string())
            }
            Some("IN" | "START") => {
                if let Some(v) = number()? {
                    self.start = v;
                    self.next = None;
                }
                Ok(self.start.to_string())
            }
            Some("OUT") => {
                if let Some(v) = number()? {
                    self.end = Some(v);
                    self.range_changed().map_err(failed)?;
                }
                Ok(self.limit().unwrap_or(0).to_string())
            }
            Some("LENGTH") => {
                if let Some(v) = number()? {
                    self.end = Some(self.start + v);
                    self.range_changed().map_err(failed)?;
                }
                Ok(self.length().unwrap_or(0).to_string())
            }
            Some("SEEK") => {
                let base = match value.ok_or(AmcpError::MissingParameter)?.to_uppercase().as_str() {
                    "REL" => self.pos.saturating_sub(1),
                    "IN" => self.start,
                    "OUT" => self.start + length,
                    "END" => self.total.unwrap_or(0),
                    n => n.parse().map_err(|_| AmcpError::BadParameter)?,
                };
                let offset: i64 = match p.get(2) {
                    Some(o) => o.parse().map_err(|_| AmcpError::BadParameter)?,
                    None => 0,
                };
                let target = base.saturating_add_signed(offset);
                let shown = std::mem::take(&mut self.shown);
                self.seek(target).map_err(failed)?;
                self.shown = shown;
                Ok(target.to_string())
            }
            _ => Err(AmcpError::BadParameter),
        }
    }

    fn state(&self, out: &mut State) {
        let fps = self.source.format.fps();
        let secs = |f: u64| f as f64 / fps;
        out.push("file/name", self.name.as_str());
        out.push("file/path", self.source.path.as_str());
        out.push("file/clip", vec![secs(self.start), secs(self.length().unwrap_or(0))]);
        out.push("file/time", vec![secs(self.pos.saturating_sub(1)), secs(self.total.unwrap_or(0))]);
        out.push("loop", self.looping);
    }
}

fn video_filter(info: &MediaInfo, format: &Format, p: &[String]) -> String {
    let mut f: Vec<String> = Vec::new();
    let custom = params::get(p, "VF").or_else(|| params::get(p, "FILTER"));
    if let Some(custom) = custom {
        f.push(custom.to_lowercase().replace("deinterlace_bob", "yadif=1:-1").replace("deinterlace", "yadif=0:-1"));
    } else if info.interlaced {
        // Um quadro por campo quando o canal tem taxa para mostrá-los.
        let source_fps = info.rate.0 as f64 / info.rate.1.max(1) as f64;
        let mode = if format.fps() > source_fps * 1.5 { "send_field" } else { "send_frame" };
        f.push(format!("bwdif=mode={mode}:deint=interlaced"));
    }
    f.push(format!("fps=fps={}/{}:start_time=0", format.fps_n, format.fps_d));
    let (w, h) = (format.width, format.height);
    // Sem indicação no arquivo o FFmpeg supõe BT.601, errado para HD.
    let matrix = if !info.color_tagged && info.height >= 720 { ":in_color_matrix=bt709" } else { "" };
    let scale = |extra: &str| format!("scale={w}:{h}:flags=bicubic{matrix}{extra},format=bgra");
    let pad = format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0");
    f.push(match ScaleMode::from_params(p) {
        ScaleMode::Stretch => scale(""),
        ScaleMode::Fit => format!("{},{pad}", scale(":force_original_aspect_ratio=decrease")),
        ScaleMode::Fill => format!("{},crop={w}:{h}", scale(":force_original_aspect_ratio=increase")),
        ScaleMode::Original => format!("format=bgra,crop=min(iw\\,{w}):min(ih\\,{h}),{pad}"),
    });
    f.join(",")
}

fn audio_filter(p: &[String]) -> String {
    let base = "aresample=async=1:first_pts=0";
    params::get(p, "AF").map_or(base.to_string(), |af| format!("{},{base}", af.to_lowercase()))
}
