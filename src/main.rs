//! Servidor de testes compatível com o AMCP do CasparCG, pensado para macOS.
//!
//! Baseado no comportamento do CasparCG Server (https://github.com/CasparCG/server), GPLv3 ou posterior.

mod amcp;
mod audio;
mod channel;
mod compositor;
mod config;
mod ffmpeg;
mod format;
mod frame;
mod html;
mod library;
mod media;
mod ndi;
mod osc;
mod params;
mod producer;
mod screen;
mod server;
mod stage;
mod state;
mod transform;
mod transition;
mod tween;

use anyhow::{Context, Result};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

pub const SAMPLE_RATE: u32 = 48000;

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        println!("[{}] {}", chrono::Local::now().format("%H:%M:%S%.3f"), format_args!($($arg)*))
    };
}

const USAGE: &str = "\
Uso: casparcg-rs [opções] [arquivo de configuração]

  --no-gui       não abre janelas (as saídas <screen> são ignoradas)
  --version      mostra a versão
  --help         mostra esta ajuda

Sem arquivo, usa o casparcg.config da pasta atual.";

fn main() -> Result<()> {
    let mut file = PathBuf::from("casparcg.config");
    let mut gui = true;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--no-gui" => gui = false,
            "--version" => {
                println!("{}", server::VERSION);
                return Ok(());
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            a if a.starts_with('-') => anyhow::bail!("opção desconhecida: {a}\n\n{USAGE}"),
            a => file = a.into(),
        }
    }
    let config = config::Config::load(&file)?;
    for dir in [&config.paths.media, &config.paths.data, &config.paths.template] {
        std::fs::create_dir_all(dir).with_context(|| format!("não foi possível criar {}", dir.display()))?;
    }
    // Falha aqui, antes de abrir janelas, se já houver um servidor rodando.
    let port = config.amcp_port;
    let listener = TcpListener::bind(("0.0.0.0", port))
        .with_context(|| format!("porta {port} ocupada; há outro CasparCG rodando?"))?;

    prevent_app_nap();
    html::configure(html::Settings {
        host_dir: html_host_dir(&config.paths.base),
        gpu: config.html_gpu,
        debug_port: config.html_debug_port,
    });
    std::thread::spawn(html::warm_up);

    let event_loop = if gui { Some(screen::create_event_loop()?) } else { None };
    let server = server::Server::start(config, event_loop.as_ref().map(|e| e.create_proxy()));
    log!("AMCP na porta {port}");
    let accept = std::thread::spawn(move || amcp::listen(server, listener));
    match event_loop {
        Some(e) => screen::run(e),
        None => accept.join().map_err(|_| anyhow::anyhow!("o servidor AMCP terminou")),
    }
}

/// A pasta html-host fica ao lado da configuração, do executável ou, em desenvolvimento, do código.
fn html_host_dir(base: &Path) -> PathBuf {
    let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("html-host")));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("html-host");
    let options = [Some(base.join("html-host")), exe, Some(source.clone())];
    options.into_iter().flatten().find(|p| p.join("main.js").is_file()).unwrap_or(source)
}

/// Sem isto o macOS desacelera o processo quando a janela fica coberta, e o NDI começa a engasgar.
#[cfg(target_os = "macos")]
fn prevent_app_nap() {
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
    let options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
    let reason = NSString::from_str("reprodução de vídeo em tempo real");
    let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason);
    // A atividade vale enquanto o objeto existir, ou seja, até o fim do processo.
    std::mem::forget(activity);
}

#[cfg(not(target_os = "macos"))]
fn prevent_app_nap() {}
