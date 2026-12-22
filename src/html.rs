//! Templates HTML, renderizados por um processo Electron (veja html-host/main.js).
//!
//! O Electron usa o mesmo Chromium do CEF do CasparCG original, e entrega BGRA com alpha.

use crate::amcp::AmcpError;
use crate::format::Format;
use crate::frame::{DrawFrame, Image};
use crate::producer::Producer;
use crate::state::State;
use anyhow::{Context, Result};
use crossbeam_channel::{unbounded, Sender};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Quadros em espera: absorve a diferença entre o relógio do navegador e o do canal.
const QUEUE: usize = 3;

pub struct Settings {
    pub host_dir: PathBuf,
    pub gpu: bool,
    pub debug_port: u16,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();
static HOST: Mutex<Option<Arc<Host>>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

pub fn configure(settings: Settings) {
    let _ = SETTINGS.set(settings);
}

/// Sobe o navegador antes do primeiro CG ADD, que senão demoraria alguns segundos.
pub fn warm_up() {
    if let Err(e) = Host::get() {
        crate::log!("aviso: templates HTML indisponíveis: {e:#}");
    }
}

#[derive(Default)]
struct Page {
    frames: Mutex<Frames>,
}

#[derive(Default)]
struct Frames {
    queue: VecDeque<Arc<Image>>,
    /// Último recebido (base das atualizações parciais) e último mostrado.
    newest: Option<Arc<Image>>,
    shown: Option<Arc<Image>>,
    removed: bool,
    failed: bool,
}

struct Host {
    outgoing: Sender<String>,
    pages: Mutex<HashMap<u32, Arc<Page>>>,
    alive: AtomicBool,
}

impl Host {
    fn get() -> Result<Arc<Host>> {
        let mut slot = HOST.lock().unwrap();
        if let Some(h) = slot.as_ref().filter(|h| h.alive.load(Ordering::Relaxed)) {
            return Ok(h.clone());
        }
        let host = Host::spawn()?;
        *slot = Some(host.clone());
        Ok(host)
    }

    fn spawn() -> Result<Arc<Host>> {
        let settings = SETTINGS.get().context("HTML não configurado")?;
        let electron = electron_binary(&settings.host_dir).with_context(|| {
            format!("Electron não instalado; rode `npm run setup` em {}", settings.host_dir.display())
        })?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let mut cmd = Command::new(electron);
        cmd.arg(&settings.host_dir)
            .env("CASPAR_HTML_PORT", listener.local_addr()?.port().to_string())
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null());
        if settings.gpu {
            cmd.env("CASPAR_HTML_GPU", "1");
        }
        if settings.debug_port != 0 {
            cmd.env("CASPAR_HTML_DEBUG_PORT", settings.debug_port.to_string());
        }
        if std::env::var_os("CASPAR_HTML_VERBOSE").is_none() {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        let mut child = cmd.spawn().context("não foi possível iniciar o Electron")?;

        let (tx, rx) = unbounded::<String>();
        let host = Arc::new(Host { outgoing: tx, pages: Default::default(), alive: AtomicBool::new(true) });
        let h = host.clone();
        std::thread::spawn(move || {
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break Some(s),
                    Err(_) if !matches!(child.try_wait(), Ok(None)) => break None,
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            };
            if let Some(stream) = stream {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                if let Ok(mut writer) = stream.try_clone() {
                    std::thread::spawn(move || {
                        for line in rx {
                            if writer.write_all(line.as_bytes()).is_err() {
                                return;
                            }
                        }
                    });
                }
                let _ = h.read(stream);
            }
            h.alive.store(false, Ordering::Relaxed);
            for page in h.pages.lock().unwrap().values() {
                page.frames.lock().unwrap().failed = true;
            }
            let _ = child.kill();
            let _ = child.wait();
            crate::log!("erro: o processo dos templates HTML terminou; ele reinicia no próximo CG ADD");
        });
        Ok(host)
    }

    fn send(&self, msg: Value) {
        let _ = self.outgoing.send(format!("{msg}\n"));
    }

    fn read(&self, stream: TcpStream) -> std::io::Result<()> {
        let mut stream = BufReader::with_capacity(1 << 20, stream);
        loop {
            let mut header = [0u8; 36];
            stream.read_exact(&mut header)?;
            let field = |i: usize| u32::from_le_bytes(header[i * 4..i * 4 + 4].try_into().unwrap()) as usize;
            let (kind, id, len) = (field(0), field(1) as u32, field(2));
            let page = self.pages.lock().unwrap().get(&id).cloned();
            if kind == 1 {
                let (w, h, x, y, cols, rows) = (field(3), field(4), field(5), field(6), field(7), field(8));
                if len != cols * rows * 4 || x + cols > w || y + rows > h {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                let mut img = Image::uninit(w, h);
                if (cols, rows) != (w, h) {
                    let base = page.as_ref().and_then(|p| p.frames.lock().unwrap().newest.clone());
                    match base.filter(|b| (b.width, b.height) == (w, h)) {
                        Some(b) => img.data.copy_from_slice(&b.data),
                        None => img.data.fill(0),
                    }
                }
                if cols == w {
                    stream.read_exact(&mut img.data[y * w * 4..][..len])?;
                } else {
                    for row in img.data[y * w * 4..].chunks_exact_mut(w * 4).take(rows) {
                        stream.read_exact(&mut row[x * 4..][..cols * 4])?;
                    }
                }
                if let Some(page) = page {
                    let mut f = page.frames.lock().unwrap();
                    let img = Arc::new(img);
                    f.newest = Some(img.clone());
                    if f.queue.len() >= QUEUE {
                        f.queue.pop_front();
                    }
                    f.queue.push_back(img);
                }
                continue;
            }
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body)?;
            let Ok(msg) = serde_json::from_slice::<Value>(&body) else { continue };
            let text = msg["message"].as_str().unwrap_or("");
            match msg["event"].as_str() {
                // Avisos do Electron sobre opções que ligamos de propósito, sem relação com o template.
                Some("log") if text.contains("Electron Security Warning") => {}
                Some("log") => {
                    let level = msg["level"].as_str().unwrap_or("info");
                    let file = msg["source"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
                    crate::log!("template {id} [{level}] {text} ({file}:{})", msg["line"]);
                }
                Some("fail") => {
                    crate::log!("erro: template {id}: {text}");
                    if let Some(p) = page {
                        p.frames.lock().unwrap().failed = true;
                    }
                }
                Some("removed") => {
                    if let Some(p) = page {
                        *p.frames.lock().unwrap() = Frames { removed: true, ..Default::default() };
                    }
                }
                _ => {}
            }
        }
    }
}

fn electron_binary(host_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CASPAR_ELECTRON") {
        return Some(p.into());
    }
    let dist = host_dir.join("node_modules/electron/dist");
    ["Electron.app/Contents/MacOS/Electron", "electron.exe", "electron"]
        .iter()
        .map(|p| dist.join(p))
        .find(|p| p.is_file())
}

/// Transforma o nome de um template em URL. `None` se não existir nem for uma URL.
///
/// Aceita parâmetros depois do nome (`placar?time=A`), como o original.
pub fn resolve_url(name: &str, template_dir: &Path) -> Option<String> {
    let lower = name.to_lowercase();
    if ["http://", "https://", "file://", "data:"].iter().any(|s| lower.starts_with(s)) {
        return Some(name.to_string());
    }
    let (file, query) = match name.find('?') {
        Some(i) => name.split_at(i),
        None => (name, ""),
    };
    let path = crate::media::find(template_dir, file, &["html", "htm"])?;
    let path = std::path::absolute(path).ok()?.to_string_lossy().replace('\\', "/");
    let mut url = String::from("file://");
    if !path.starts_with('/') {
        url.push('/');
    }
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' | b'~' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    Some(url + query)
}

/// `width=` e `height=` na URL mudam o tamanho da página.
fn url_dimension(url: &str, key: &str) -> Option<usize> {
    let rest = &url[url.find(key)? + key.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|v| (1..=8192).contains(v))
}

pub struct HtmlProducer {
    url: String,
    id: u32,
    host: Arc<Host>,
    page: Arc<Page>,
}

impl HtmlProducer {
    pub fn open(url: &str, format: &Format) -> Result<HtmlProducer> {
        let host = Host::get()?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let page = Arc::new(Page::default());
        host.pages.lock().unwrap().insert(id, page.clone());
        let (width, height) = match (url_dimension(url, "width="), url_dimension(url, "height=")) {
            (Some(w), Some(h)) => (w, h),
            _ => (format.width, format.height),
        };
        host.send(json!({
            "cmd": "create", "id": id, "url": url,
            "width": width, "height": height, "fps": format.fps(),
        }));
        crate::log!("template {id}: {url}");
        Ok(HtmlProducer { url: url.to_string(), id, host, page })
    }
}

impl Drop for HtmlProducer {
    fn drop(&mut self) {
        self.host.pages.lock().unwrap().remove(&self.id);
        self.host.send(json!({ "cmd": "close", "id": self.id }));
    }
}

fn draw(image: &Option<Arc<Image>>) -> DrawFrame {
    image.as_ref().map(|i| DrawFrame::image(i.clone())).unwrap_or_default()
}

impl Producer for HtmlProducer {
    fn name(&self) -> &'static str {
        "html"
    }

    fn receive(&mut self, _samples: usize) -> Option<DrawFrame> {
        let mut f = self.page.frames.lock().unwrap();
        if f.queue.len() == QUEUE {
            f.queue.pop_front();
        }
        if let Some(img) = f.queue.pop_front() {
            f.shown = Some(img);
        }
        Some(draw(&f.shown))
    }

    fn last_frame(&mut self) -> DrawFrame {
        let f = self.page.frames.lock().unwrap();
        draw(if f.shown.is_some() { &f.shown } else { &f.newest })
    }

    fn is_ready(&mut self) -> bool {
        let f = self.page.frames.lock().unwrap();
        f.newest.is_some() || f.failed || f.removed
    }

    fn call(&mut self, params: &[String]) -> Result<String, AmcpError> {
        let code = params.first().ok_or(AmcpError::MissingParameter)?;
        self.host.send(if code == "RELOAD" {
            json!({ "cmd": "reload", "id": self.id })
        } else {
            json!({ "cmd": "js", "id": self.id, "code": code })
        });
        Ok(String::new())
    }

    fn state(&self, out: &mut State) {
        out.push("file/path", self.url.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let dir = std::env::temp_dir().join(format!("casparcg-rs-tpl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Placar #1 ção.html"), b"").unwrap();
        let url = resolve_url("PLACAR #1 ÇÃO?time=A&width=640&height=360", &dir).unwrap();
        assert!(url.ends_with("/Placar%20%231%20%C3%A7%C3%A3o.html?time=A&width=640&height=360"), "{url}");
        assert!(url.starts_with("file:///"));
        assert_eq!((url_dimension(&url, "width="), url_dimension(&url, "height=")), (Some(640), Some(360)));
        assert!(resolve_url("nada", &dir).is_none());
        assert_eq!(resolve_url("https://a.b/x", &dir).unwrap(), "https://a.b/x");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
