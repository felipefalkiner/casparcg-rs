//! Leitura do `casparcg.config`, no mesmo formato do CasparCG.

use crate::format::Format;
use crate::screen::{ScreenConfig, Stretch};
use anyhow::{bail, Context, Result};
use roxmltree::{Document, Node};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub base: PathBuf,
    pub media: PathBuf,
    pub data: PathBuf,
    pub template: PathBuf,
}

#[derive(Clone, Debug)]
pub enum ConsumerConfig {
    Screen(ScreenConfig),
    Audio(Option<String>),
    Ndi(Option<String>),
}

pub struct ChannelConfig {
    pub format: Format,
    pub consumers: Vec<ConsumerConfig>,
    /// Comandos `PLAY` da seção `<producers>`: camada e parâmetros.
    pub producers: Vec<(i32, String)>,
}

pub struct Config {
    pub paths: Paths,
    pub channels: Vec<ChannelConfig>,
    pub amcp_port: u16,
    pub osc_port: u16,
    pub osc_to_clients: bool,
    pub osc_targets: Vec<SocketAddr>,
    pub html_gpu: bool,
    pub html_debug_port: u16,
    pub raw: String,
}

fn child<'a>(node: Node<'a, 'a>, path: &str) -> Option<Node<'a, 'a>> {
    path.split('/').try_fold(node, |n, name| n.children().find(|c| c.has_tag_name(name)))
}

fn text<'a>(node: Node<'a, 'a>, path: &str) -> Option<&'a str> {
    child(node, path)?.text().map(str::trim).filter(|t| !t.is_empty())
}

fn flag(node: Node, path: &str, default: bool) -> bool {
    text(node, path).map_or(default, |t| t.eq_ignore_ascii_case("true") || t == "1")
}

fn elements<'a>(node: Node<'a, 'a>, path: &str) -> Vec<Node<'a, 'a>> {
    child(node, path).map(|n| n.children().filter(Node::is_element).collect()).unwrap_or_default()
}

impl Config {
    pub fn load(file: &Path) -> Result<Config> {
        let raw = std::fs::read_to_string(file).with_context(|| format!("não foi possível ler {}", file.display()))?;
        let base = std::path::absolute(file)?.parent().unwrap_or(Path::new(".")).to_path_buf();
        Config::parse(&raw, &base).with_context(|| format!("erro em {}", file.display()))
    }

    pub fn parse(raw: &str, base: &Path) -> Result<Config> {
        let doc = Document::parse(raw.trim_start_matches('\u{feff}'))?;
        let root = doc.root_element();
        let folder = |key: &str, default: &str| base.join(text(root, &format!("paths/{key}")).unwrap_or(default));
        let paths = Paths {
            base: base.to_path_buf(),
            media: folder("media-path", "media/"),
            data: folder("data-path", "data/"),
            template: folder("template-path", "template/"),
        };

        for node in elements(root, "video-modes") {
            let id = text(node, "id").unwrap_or("");
            let number = |key: &str, default: u32| -> Result<u32> {
                text(node, key)
                    .map_or(Ok(default), |t| t.parse().with_context(|| format!("video-mode {id}: {key} inválido: {t}")))
            };
            // <cadence> é dispensável: as amostras por quadro são calculadas a partir da taxa.
            let size = (number("width", 0)? as usize, number("height", 0)? as usize);
            Format::register(id, size, number("time-scale", 60000)?, number("duration", 1000)?, number("field-count", 1)?)?;
        }

        let mut channels = Vec::new();
        for node in elements(root, "channels") {
            let mode = text(node, "video-mode").unwrap_or("PAL");
            let format = Format::parse(mode).with_context(|| format!("video-mode desconhecido: {mode}"))?;
            let mut consumers = Vec::new();
            for c in elements(node, "consumers") {
                match c.tag_name().name() {
                    "screen" => consumers.push(ConsumerConfig::Screen(screen(c))),
                    "system-audio" => {
                        consumers.push(ConsumerConfig::Audio(text(c, "device-name").map(str::to_string)))
                    }
                    "ndi" => consumers.push(ConsumerConfig::Ndi(text(c, "name").map(str::to_string))),
                    other => crate::log!("aviso: saída <{other}> não é suportada e foi ignorada"),
                }
            }
            let producers = elements(node, "producers")
                .into_iter()
                .filter_map(|p| Some((p.attribute("id")?.parse().ok()?, p.text()?.trim().to_string())))
                .collect();
            channels.push(ChannelConfig { format, consumers, producers });
        }
        if channels.is_empty() {
            bail!("nenhum canal em <channels>");
        }

        let number = |path: &str, default: u16| -> Result<u16> {
            text(root, path).map_or(Ok(default), |t| t.parse().with_context(|| format!("{path} inválido: {t}")))
        };
        let mut osc_targets = Vec::new();
        for c in elements(root, "osc/predefined-clients") {
            let addr = format!("{}:{}", text(c, "address").unwrap_or(""), text(c, "port").unwrap_or(""));
            osc_targets.push(addr.parse().with_context(|| format!("cliente OSC inválido: {addr}"))?);
        }
        Ok(Config {
            paths,
            channels,
            amcp_port: number("controllers/tcp/port", 5250)?,
            osc_port: number("osc/default-port", 6250)?,
            osc_to_clients: !flag(root, "osc/disable-send-to-amcp-clients", false),
            osc_targets,
            html_gpu: flag(root, "html/enable-gpu", false),
            html_debug_port: number("html/remote-debugging-port", 0)?,
            raw: raw.to_string(),
        })
    }
}

fn screen(node: Node) -> ScreenConfig {
    let number = |path: &str| text(node, path).and_then(|t| t.parse::<i32>().ok());
    let size = match (number("width"), number("height")) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    };
    ScreenConfig {
        name: text(node, "name").map(str::to_string),
        device: number("device").unwrap_or(0).max(0) as usize,
        fullscreen: !flag(node, "windowed", true),
        borderless: flag(node, "borderless", false),
        always_on_top: flag(node, "always-on-top", false),
        key_only: flag(node, "key-only", false),
        stretch: match text(node, "stretch") {
            Some("none") => Stretch::None,
            Some("uniform") => Stretch::Uniform,
            Some("uniform_to_fill") => Stretch::UniformToFill,
            _ => Stretch::Fill,
        },
        position: number("x").zip(number("y")),
        size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let c = Config::parse(include_str!("../casparcg.config"), Path::new("/x")).unwrap();
        assert_eq!(c.channels[0].format.name, "1080p5000");
        assert_eq!(c.amcp_port, 5250);
        assert!(c.osc_to_clients);
    }

    #[test]
    fn custom_video_modes() {
        let xml = |mode: &str| {
            format!(
                "<configuration><video-modes><video-mode>{mode}</video-mode></video-modes><channels><channel>\
                 <video-mode>TELAO</video-mode></channel></channels></configuration>"
            )
        };
        let mode = "<id>telao</id><width>5040</width><height>1680</height><time-scale>30000</time-scale>\
                    <duration>1000</duration><cadence>1600</cadence>";
        for _ in 0..2 {
            let c = Config::parse(&xml(mode), Path::new("/x")).unwrap();
            let f = &c.channels[0].format;
            assert_eq!((f.width, f.height, f.fps(), f.samples_for_frame(3)), (5040, 1680, 30.0, 1600));
        }
        for bad in ["<id>ruim</id>", "<width>10</width><height>10</height>", &mode.replace("telao", "720p5000")] {
            assert!(Config::parse(&xml(bad), Path::new("/x")).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_consumers_and_rejects_bad_modes() {
        let xml = |mode: &str| {
            format!(
                "<configuration><channels><channel><video-mode>{mode}</video-mode><consumers>\
                 <screen><stretch>uniform</stretch><windowed>false</windowed></screen><ndi><name>A</name></ndi>\
                 <decklink/></consumers><producers><producer id=\"5\">AMB LOOP</producer></producers>\
                 </channel></channels></configuration>"
            )
        };
        let c = Config::parse(&xml("720p5000"), Path::new("/x")).unwrap();
        assert_eq!(c.channels[0].consumers.len(), 2);
        assert_eq!(c.channels[0].producers, [(5, "AMB LOOP".to_string())]);
        assert!(matches!(&c.channels[0].consumers[0], ConsumerConfig::Screen(s) if s.fullscreen));
        assert!(Config::parse(&xml("banana"), Path::new("/x")).is_err());
    }
}
