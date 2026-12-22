//! Protocolo AMCP: leitura dos comandos, execução e respostas.
//!
//! Cada comando tem duas etapas. A preparação pode ser lenta (abrir um vídeo) e não segura o canal;
//! a ação que ela devolve é rápida e roda com os canais travados. É isso que permite ao `COMMIT`
//! aplicar um lote inteiro no mesmo quadro.

use crate::channel::Consumer;
use crate::compositor::Blend;
use crate::format::Format;
use crate::params::{self, tokenize};
use crate::producer;
use crate::screen::ScreenConfig;
use crate::server::{Server, VERSION};
use crate::stage::{Change, Stage};
use crate::transform::Transform;
use crate::transition::{TransitionInfo, TransitionProducer};
use crate::tween::Tween;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, MutexGuard};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AmcpError {
    MissingParameter,
    BadParameter,
    FileNotFound,
    Failed,
    NotImplemented,
}

impl AmcpError {
    fn code(self) -> u16 {
        match self {
            AmcpError::MissingParameter => 402,
            AmcpError::BadParameter => 403,
            AmcpError::FileNotFound => 404,
            AmcpError::Failed => 501,
            AmcpError::NotImplemented => 600,
        }
    }
}

type Reply = Result<String, AmcpError>;
type Stages<'a> = [MutexGuard<'a, Stage>];
type Action = Box<dyn FnOnce(&mut Stages) -> Reply>;

/// Camada usada quando o comando CG não indica nenhuma.
const CG_LAYER: i32 = 9999;

/// Comandos por canal e o mínimo de parâmetros de cada um.
const CHANNEL_COMMANDS: &[(&str, usize)] = &[
    ("LOADBG", 1),
    ("LOAD", 0),
    ("PLAY", 0),
    ("PAUSE", 0),
    ("RESUME", 0),
    ("STOP", 0),
    ("CLEAR", 0),
    ("CALL", 1),
    ("CALLBG", 1),
    ("SWAP", 1),
    ("ADD", 1),
    ("REMOVE", 0),
    ("PRINT", 0),
    ("SET", 2),
    ("APPLY", 1),
    ("INFO", 0),
    ("CG ADD", 3),
    ("CG PLAY", 1),
    ("CG STOP", 1),
    ("CG NEXT", 1),
    ("CG REMOVE", 1),
    ("CG CLEAR", 0),
    ("CG UPDATE", 2),
    ("CG INVOKE", 2),
    ("MIXER KEYER", 0),
    ("MIXER INVERT", 0),
    ("MIXER BLEND", 0),
    ("MIXER OPACITY", 0),
    ("MIXER BRIGHTNESS", 0),
    ("MIXER SATURATION", 0),
    ("MIXER CONTRAST", 0),
    ("MIXER LEVELS", 0),
    ("MIXER FILL", 0),
    ("MIXER CLIP", 0),
    ("MIXER ANCHOR", 0),
    ("MIXER CROP", 0),
    ("MIXER ROTATION", 0),
    ("MIXER PERSPECTIVE", 0),
    ("MIXER VOLUME", 0),
    ("MIXER MASTERVOLUME", 0),
    ("MIXER GRID", 1),
    ("MIXER COMMIT", 0),
    ("MIXER CLEAR", 0),
    // Existem no CasparCG, mas não aqui: respondem 600.
    ("MIXER CHROMA", 0),
    ("MIXER WHITEBALANCE", 0),
    ("MIXER LIFT", 0),
    ("MIXER MIDTONE", 0),
    ("MIXER GAIN", 0),
    ("MIXER HUESHIFT", 0),
    ("MIXER TONEBALANCE", 0),
    ("MIXER SPLITTONE", 0),
    ("MIXER CDL", 0),
];

const GLOBAL_COMMANDS: &[(&str, usize)] = &[
    ("CLEAR ALL", 0),
    ("DATA STORE", 2),
    ("DATA RETRIEVE", 1),
    ("DATA LIST", 0),
    ("DATA REMOVE", 1),
    ("CINF", 1),
    ("CLS", 0),
    ("FLS", 0),
    ("TLS", 0),
    ("VERSION", 0),
    ("DIAG", 0),
    ("KILL", 0),
    ("RESTART", 0),
    ("INFO", 0),
    ("INFO CONFIG", 0),
    ("INFO PATHS", 0),
    ("OSC SUBSCRIBE", 1),
    ("OSC UNSUBSCRIBE", 1),
    ("LOG LEVEL", 0),
    ("LOCK", 2),
    ("CHANNEL_GRID", 0),
    ("THUMBNAIL LIST", 0),
    ("THUMBNAIL RETRIEVE", 1),
    ("THUMBNAIL GENERATE", 1),
    ("THUMBNAIL GENERATE_ALL", 0),
    ("INFO SERVER", 0),
    ("GL INFO", 0),
    ("GL GC", 0),
];

#[derive(Clone, Debug, PartialEq)]
struct Command {
    name: &'static str,
    /// Índice a partir de zero.
    channel: Option<usize>,
    layer: Option<i32>,
    params: Vec<String>,
}

impl Command {
    /// `None` se o comando não existe ou não tem parâmetros suficientes.
    fn parse(mut tokens: Vec<String>, channels: usize) -> Option<Command> {
        if tokens.is_empty() {
            return None;
        }
        let verb = tokens.remove(0).to_uppercase();
        let spec = tokens.first().and_then(|t| {
            let mut parts = t.trim().splitn(2, '-');
            let channel: i64 = parts.next()?.parse().ok()?;
            Some((channel, parts.next().and_then(|l| l.parse::<i32>().ok())))
        });
        if let Some((channel, layer)) = spec {
            if (1..=channels as i64).contains(&channel) {
                if let Some((name, params)) = find(CHANNEL_COMMANDS, &verb, &tokens[1..]) {
                    return Some(Command { name, channel: Some(channel as usize - 1), layer, params });
                }
            }
        }
        // O primeiro parâmetro numérico pode não ser um canal.
        let (name, params) = find(GLOBAL_COMMANDS, &verb, &tokens)?;
        Some(Command { name, channel: None, layer: None, params })
    }
}

fn find(table: &[(&'static str, usize)], verb: &str, tokens: &[String]) -> Option<(&'static str, Vec<String>)> {
    let lookup = |name: &str| table.iter().find(|c| c.0 == name);
    if let Some(sub) = tokens.first() {
        if let Some(c) = lookup(&format!("{verb} {}", sub.to_uppercase())) {
            if tokens.len() > c.1 {
                return Some((c.0, tokens[1..].to_vec()));
            }
        }
    }
    lookup(verb).filter(|c| tokens.len() >= c.1).map(|c| (c.0, tokens.to_vec()))
}

/// Aceita conexões AMCP para sempre.
pub fn listen(server: Arc<Server>, listener: TcpListener) {
    static CLIENTS: AtomicU64 = AtomicU64::new(1);
    for stream in listener.incoming().flatten() {
        let server = server.clone();
        let id = CLIENTS.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let Ok(addr) = stream.peer_addr() else { return };
            crate::log!("cliente conectado: {addr}");
            if server.config.osc_to_clients {
                server.osc.subscribe(id, SocketAddr::new(addr.ip(), server.config.osc_port));
            }
            let _ = Client { server: &server, id, addr, batch: None }.serve(stream);
            server.osc.unsubscribe(id, None);
            crate::log!("cliente desconectado: {addr}");
        });
    }
}

struct Client<'a> {
    server: &'a Server,
    id: u64,
    addr: SocketAddr,
    /// Comandos acumulados desde o BEGIN, com seus REQ.
    batch: Option<(String, Vec<(String, Command)>)>,
}

impl Client<'_> {
    fn serve(&mut self, stream: TcpStream) -> std::io::Result<()> {
        stream.set_nodelay(true)?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                return Ok(());
            }
            pending.extend(&chunk[..n]);
            // O fim de comando é \r\n. Um \n sozinho também serve, para dar para usar o netcat.
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.trim().is_empty() {
                    continue;
                }
                if line.trim().eq_ignore_ascii_case("BYE") {
                    return Ok(());
                }
                let reply = self.handle(line);
                writer.write_all(reply.as_bytes())?;
            }
        }
    }

    fn handle(&mut self, line: &str) -> String {
        let mut tokens = tokenize(line);
        if tokens.first().is_some_and(|t| t.eq_ignore_ascii_case("PING")) {
            tokens[0] = "PONG".into();
            return tokens.join(" ") + "\r\n";
        }
        crate::log!("{}: {line}", self.addr);
        if tokens.first().is_some_and(|t| t.starts_with('/')) {
            tokens.remove(0);
        }
        let mut request = String::new();
        if tokens.first().is_some_and(|t| t.eq_ignore_ascii_case("REQ")) {
            if tokens.len() < 2 {
                return "402 REQ ERROR\r\n".into();
            }
            request = tokens[1].clone();
            tokens.drain(..2);
        }
        let prefix = |request: &str, text: String| match request {
            "" => text,
            id => format!("RES {id} {text}"),
        };
        let unknown = prefix(&request, format!("400 ERROR\r\n{line}\r\n"));
        match (tokens.first().map(|t| t.to_uppercase()).as_deref(), self.batch.is_some()) {
            (Some("BEGIN"), false) => {
                self.batch = Some((request, Vec::new()));
                return String::new();
            }
            (Some("DISCARD"), true) => {
                self.batch = None;
                return String::new();
            }
            (Some("COMMIT"), true) => {
                let (request, commands) = self.batch.take().unwrap();
                let (mut out, mut failed) = (String::new(), false);
                for ((id, command), reply) in commands.iter().zip(self.run(&commands)) {
                    failed |= reply.is_err();
                    // Dentro do lote só responde o que tem REQ.
                    if !id.is_empty() {
                        out += &prefix(id, render(command.name, reply));
                    }
                }
                let result = if failed { "202 COMMIT PARTIAL\r\n" } else { "202 COMMIT OK\r\n" };
                return out + &prefix(&request, result.into());
            }
            (Some("BEGIN" | "COMMIT" | "DISCARD"), _) => return unknown,
            _ => {}
        }
        let Some(command) = Command::parse(tokens, self.server.channels.len()) else { return unknown };
        if let Some((_, commands)) = &mut self.batch {
            commands.push((request, command));
            return String::new();
        }
        let name = command.name;
        let reply = self.run(&[(String::new(), command)]).remove(0);
        prefix(&request, render(name, reply))
    }

    fn run(&self, commands: &[(String, Command)]) -> Vec<Reply> {
        let actions: Vec<_> = commands
            .iter()
            .map(|(_, c)| prepare(self.server, c, Some((self.id, self.addr))))
            .collect();
        let mut stages: Vec<_> = self.server.channels.iter().map(|c| c.stage()).collect();
        actions.into_iter().map(|a| a.and_then(|a| a(&mut stages))).collect()
    }
}

fn render(name: &str, reply: Reply) -> String {
    match reply {
        Ok(text) => text,
        Err(e) => {
            crate::log!("erro: {name}: {e:?}");
            format!("{} {name} FAILED\r\n", e.code())
        }
    }
}

/// Executa um comando interno (a seção `<producers>` da configuração).
pub fn execute(server: &Server, line: &str) {
    let Some(command) = Command::parse(tokenize(line), server.channels.len()) else {
        return crate::log!("erro: comando inválido: {line}");
    };
    let reply = prepare(server, &command, None).and_then(|action| {
        let mut stages: Vec<_> = server.channels.iter().map(|c| c.stage()).collect();
        action(&mut stages)
    });
    let _ = render(command.name, reply);
}

fn parse<T: std::str::FromStr>(p: &[String], i: usize) -> Result<T, AmcpError> {
    p.get(i).ok_or(AmcpError::MissingParameter)?.trim().parse().map_err(|_| AmcpError::BadParameter)
}

fn number(p: &[String], i: usize) -> Result<f64, AmcpError> {
    parse::<f64>(p, i).and_then(|v| if v.is_finite() { Ok(v) } else { Err(AmcpError::BadParameter) })
}

fn ok(text: &str) -> Result<Action, AmcpError> {
    let text = format!("{text}\r\n");
    Ok(Box::new(move |_| Ok(text)))
}

/// Ação sobre o canal do comando, com resposta fixa.
fn act(ch: usize, reply: &'static str, f: impl FnOnce(&mut Stage) + 'static) -> Result<Action, AmcpError> {
    Ok(Box::new(move |stages| {
        f(&mut stages[ch]);
        Ok(format!("{reply}\r\n"))
    }))
}

fn prepare(server: &Server, c: &Command, client: Option<(u64, SocketAddr)>) -> Result<Action, AmcpError> {
    let p = &c.params;
    let paths = &server.config.paths;
    let ch = c.channel.unwrap_or(0);
    let layer = c.layer.unwrap_or(0);
    let cg_layer = c.layer.unwrap_or(CG_LAYER);
    let has_layer = c.layer.is_some();

    if let Some(property) = c.name.strip_prefix("MIXER ") {
        return mixer(property, ch, c.layer, p.clone());
    }

    match c.name {
        "LOADBG" | "LOAD" | "PLAY" if !p.is_empty() => {
            if params::has(p, "STING") {
                crate::log!("erro: a transição STING não é suportada");
                return Err(AmcpError::NotImplemented);
            }
            let format = server.channels[ch].format();
            let clear_on_404 = params::has(p, "CLEAR_ON_404");
            let (name, auto) = (c.name, params::has(p, "AUTO") && c.name != "LOAD");
            let source = match producer::create(p, &format, paths) {
                Err(AmcpError::FileNotFound) if clear_on_404 => None,
                other => Some(other?),
            };
            let info = if name == "LOAD" { TransitionInfo::default() } else { TransitionInfo::from_params(p) };
            Ok(Box::new(move |stages| {
                let stage = &mut stages[ch];
                let missing = source.is_none();
                let source = source
                    .or_else(|| producer::StillProducer::color("EMPTY").map(|p| Box::new(p) as _))
                    .ok_or(AmcpError::Failed)?;
                let aspect = stage.aspect();
                let next = Box::new(TransitionProducer::new(source, info, aspect));
                stage.load(layer, next, name == "LOAD", auto);
                if name == "PLAY" {
                    stage.play(layer);
                }
                if missing {
                    return Err(AmcpError::FileNotFound);
                }
                Ok(format!("202 {name} OK\r\n"))
            }))
        }
        "LOAD" => act(ch, "202 LOAD OK", move |s| s.preview(layer)),
        "PLAY" => act(ch, "202 PLAY OK", move |s| s.play(layer)),
        "PAUSE" => act(ch, "202 PAUSE OK", move |s| s.pause(layer)),
        "RESUME" => act(ch, "202 RESUME OK", move |s| s.resume(layer)),
        "STOP" => act(ch, "202 STOP OK", move |s| s.stop(layer)),
        "CLEAR" => act(ch, "202 CLEAR OK", move |s| s.clear(has_layer.then_some(layer))),
        "CLEAR ALL" => Ok(Box::new(|stages| {
            stages.iter_mut().for_each(|s| s.clear(None));
            Ok("202 CLEAR ALL OK\r\n".into())
        })),
        "CALL" | "CALLBG" => {
            let (name, p) = (c.name, p.clone());
            Ok(Box::new(move |stages| {
                let stage = &mut stages[ch];
                let target = if name == "CALL" { stage.foreground(layer) } else { stage.background(layer) };
                let result = match target {
                    Some(t) => t.call(&p)?,
                    None => String::new(),
                };
                Ok(match result.as_str() {
                    "" => format!("202 {name} OK\r\n"),
                    r => format!("201 {name} OK\r\n{r}\r\n"),
                })
            }))
        }
        "SWAP" => swap(server, ch, c.layer, p),
        "SET" => {
            if !p[0].eq_ignore_ascii_case("MODE") {
                return Err(AmcpError::BadParameter);
            }
            let format = Format::parse(&p[1]).ok_or(AmcpError::BadParameter)?;
            act(ch, "202 SET MODE OK", move |s| {
                // Os producers são abertos no tamanho e na taxa do canal.
                s.clear(None);
                s.format = format;
            })
        }
        "ADD" => {
            let (index, consumer) = create_consumer(server, ch, p)?;
            server.channels[ch].add_consumer(c.layer.unwrap_or(index), consumer);
            ok("202 ADD OK")
        }
        "REMOVE" => {
            let index = match c.layer {
                Some(i) => i,
                None => consumer_index(p)?,
            };
            if server.channels[ch].remove_consumer(index) {
                ok("202 REMOVE OK")
            } else {
                Err(AmcpError::FileNotFound)
            }
        }
        "PRINT" => {
            let name = match p.first() {
                Some(n) => n.clone(),
                None => chrono::Local::now().format("%Y%m%dT%H%M%S").to_string(),
            };
            let safe = !name.is_empty() && !name.contains(':') && !name.split(['/', '\\']).any(|p| p == ".." || p.is_empty());
            let image = server.channels[ch].last_image().filter(|_| safe).ok_or(AmcpError::BadParameter)?;
            save_png(&image, &paths.media.join(format!("{name}.png"))).map_err(|e| {
                crate::log!("erro: PRINT: {e:#}");
                AmcpError::Failed
            })?;
            ok("202 PRINT OK")
        }

        "CG ADD" => {
            let _: i32 = parse(p, 0)?;
            // CG 1-20 ADD 1 "template" [label] 0/1 [dados]
            let (flag, data) = if p[2].chars().count() > 1 { (3, 4) } else { (2, 3) };
            let play = p.get(flag).ok_or(AmcpError::MissingParameter)?.starts_with('1');
            let data = match p.get(data) {
                Some(d) => template_data(server, d).unwrap_or_default(),
                None => String::new(),
            };
            let url = crate::html::resolve_url(&p[1], &paths.template).ok_or(AmcpError::FileNotFound)?;
            let format = server.channels[ch].format();
            let mut template = crate::html::HtmlProducer::open(&url, &format).map_err(|e| {
                crate::log!("erro: CG ADD: {e:#}");
                AmcpError::Failed
            })?;
            use crate::producer::Producer;
            template.call(&[update_call(&data)])?;
            if play {
                template.call(&["play()".into()])?;
            }
            act(ch, "202 CG OK", move |s| {
                s.load(cg_layer, Box::new(template), false, false);
                s.play(cg_layer);
            })
        }
        "CG CLEAR" => act(ch, "202 CG OK", move |s| s.clear(Some(cg_layer))),
        "CG PLAY" | "CG STOP" | "CG NEXT" | "CG REMOVE" | "CG UPDATE" | "CG INVOKE" => {
            let _: i32 = parse(p, 0)?;
            let name = c.name;
            let code = match name {
                "CG PLAY" => "play()".to_string(),
                "CG STOP" => "stop()".to_string(),
                "CG NEXT" => "next()".to_string(),
                "CG REMOVE" => "remove()".to_string(),
                "CG UPDATE" => update_call(&template_data(server, &p[1]).unwrap_or_default()),
                _ => {
                    let call = p[1].trim_matches([' ', '"']);
                    if call.ends_with(')') { call.to_string() } else { format!("{call}()") }
                }
            };
            Ok(Box::new(move |stages| {
                match stages[ch].foreground(cg_layer).filter(|f| f.name() == "html") {
                    Some(template) => drop(template.call(&[code])?),
                    // O original só não reclama de CG PLAY sem template.
                    None if name == "CG PLAY" => {}
                    None => return Err(AmcpError::BadParameter),
                }
                Ok(if name == "CG INVOKE" { "201 CG OK\r\n\r\n" } else { "202 CG OK\r\n" }.to_string())
            }))
        }

        "DATA STORE" => {
            let path = crate::media::data_path(&paths.data, &p[0]).ok_or(AmcpError::BadParameter)?;
            let path = crate::media::find(&paths.data, &format!("{}.ftd", p[0]), &["ftd"]).unwrap_or(path);
            let write = || -> std::io::Result<()> {
                std::fs::create_dir_all(path.parent().unwrap_or(&paths.data))?;
                std::fs::write(&path, format!("\u{feff}{}", p[1]))
            };
            write().map_err(|_| AmcpError::Failed)?;
            ok("202 DATA STORE OK")
        }
        "DATA RETRIEVE" => {
            let data = crate::media::read_data(&paths.data, &p[0]).filter(|d| !d.is_empty());
            ok(&format!("201 DATA RETRIEVE OK\r\n{}", data.ok_or(AmcpError::FileNotFound)?))
        }
        "DATA LIST" => {
            let names = crate::media::list(&paths.data, &["ftd"]);
            ok(&(names.iter().fold("200 DATA LIST OK\r\n".to_string(), |s, n| s + &n.0 + "\r\n")))
        }
        "DATA REMOVE" => {
            let file = crate::media::find(&paths.data, &format!("{}.ftd", p[0]), &["ftd"]);
            std::fs::remove_file(file.ok_or(AmcpError::FileNotFound)?).map_err(|_| AmcpError::Failed)?;
            ok("202 DATA REMOVE OK")
        }

        "CLS" => ok(&format!("200 CLS OK\r\n{}", server.library.list(&paths.media).concat())),
        "CINF" => {
            let entry = server.library.find(&paths.media, &p[0]).ok_or(AmcpError::FileNotFound)?;
            ok(&format!("201 CINF OK\r\n{}", entry.trim_end()))
        }
        "TLS" => {
            let templates = crate::media::list(&paths.template, &["html", "htm"]);
            let lines: String = templates
                .iter()
                .map(|(name, path)| {
                    let (size, date) = crate::library::stat(path);
                    format!("\"{name}\" {size} {date} html\r\n")
                })
                .collect();
            ok(&format!("200 TLS OK\r\n{lines}"))
        }
        "FLS" => ok("200 FLS OK\r\n"),
        "VERSION" => ok(&format!("201 VERSION OK\r\n{VERSION}")),
        "DIAG" => {
            for c in &server.channels {
                crate::log!("canal {}: {} quadros atrasados", c.index, c.late.load(Ordering::Relaxed));
            }
            ok("202 DIAG OK")
        }
        "KILL" | "RESTART" => {
            let restart = c.name == "RESTART";
            server.quit(if restart { 5 } else { 0 });
            ok(if restart { "202 RESTART OK" } else { "202 KILL OK" })
        }
        "INFO" if c.channel.is_some() => {
            ok(&format!("201 INFO OK\r\n{}", server.channels[ch].state().to_xml("channel")))
        }
        "INFO" => {
            let line = |c: &Arc<crate::channel::Channel>| format!("{} {} PLAYING\r\n", c.index, c.format().name);
            ok(&format!("200 INFO OK\r\n{}", server.channels.iter().map(line).collect::<String>()))
        }
        "INFO CONFIG" => ok(&format!("201 INFO CONFIG OK\r\n{}", server.config.raw.trim_end())),
        "INFO PATHS" => {
            let dir = |tag: &str, path: &std::path::Path| {
                format!("   <{tag}>{}/</{tag}>\r\n", params::xml_escape(path.to_string_lossy().trim_end_matches(['/', '\\'])))
            };
            ok(&format!(
                "201 INFO PATHS OK\r\n<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<paths>\r\n{}{}{}{}</paths>\r\n",
                dir("media-path", &paths.media),
                dir("data-path", &paths.data),
                dir("template-path", &paths.template),
                dir("initial-path", &paths.base),
            ))
        }
        "OSC SUBSCRIBE" | "OSC UNSUBSCRIBE" => {
            let port: u16 = parse(p, 0)?;
            if let Some((id, addr)) = client {
                if c.name == "OSC SUBSCRIBE" {
                    server.osc.subscribe(id, SocketAddr::new(addr.ip(), port));
                } else {
                    server.osc.unsubscribe(id, Some(port));
                }
            }
            ok(&format!("202 {} OK", c.name))
        }
        _ => Err(AmcpError::NotImplemented),
    }
}

/// Dados de um template: XML ou JSON direto, ou o nome de um arquivo gravado com DATA STORE.
fn template_data(server: &Server, value: &str) -> Option<String> {
    if value.is_empty() || value.starts_with(['<', '{']) {
        return Some(value.to_string());
    }
    crate::media::read_data(&server.config.paths.data, value)
}

/// Mesmo tratamento de aspas do html_cg_proxy do original.
fn update_call(data: &str) -> String {
    let escaped = data
        .trim_matches([' ', '"'])
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("update(\"{escaped}\")")
}

fn swap(server: &Server, ch: usize, layer: Option<i32>, p: &[String]) -> Result<Action, AmcpError> {
    let transforms = p.get(1).is_some_and(|t| t.eq_ignore_ascii_case("TRANSFORMS"));
    let mut spec = p[0].split('-');
    let other: usize = spec.next().and_then(|s| s.parse().ok()).ok_or(AmcpError::BadParameter)?;
    if other == 0 || other > server.channels.len() {
        return Err(AmcpError::BadParameter);
    }
    let other = other - 1;
    if server.channels[ch].format() != server.channels[other].format() {
        crate::log!("erro: SWAP entre canais de formatos diferentes");
        return Err(AmcpError::BadParameter);
    }
    let Some(a) = layer else {
        if other == ch {
            return ok("202 SWAP OK");
        }
        return Ok(Box::new(move |stages| {
            let (lo, hi) = stages.split_at_mut(ch.max(other));
            lo[ch.min(other)].swap_all(&mut hi[0], transforms);
            Ok("202 SWAP OK\r\n".into())
        }));
    };
    let b: i32 = spec.next().ok_or(AmcpError::MissingParameter)?.parse().map_err(|_| AmcpError::BadParameter)?;
    Ok(Box::new(move |stages| {
        let first = stages[ch].take_layer(a);
        let second = stages[other].take_layer(b);
        stages[ch].put_layer(a, second.0);
        stages[other].put_layer(b, first.0);
        let (to_a, to_b) = if transforms { (second.1, first.1) } else { (first.1, second.1) };
        stages[ch].put_transform(a, to_a);
        stages[other].put_transform(b, to_b);
        Ok("202 SWAP OK\r\n".into())
    }))
}

fn consumer_index(p: &[String]) -> Result<i32, AmcpError> {
    match p.first().ok_or(AmcpError::MissingParameter)?.to_uppercase().as_str() {
        "SCREEN" => {
            let device = p.get(1).and_then(|d| d.parse::<i32>().ok()).unwrap_or(1);
            Ok(600 + device + if params::has(p, "KEY_ONLY") { 10 } else { 0 })
        }
        "NDI" => Ok(900),
        "AUDIO" | "SYSTEM-AUDIO" => Ok(500),
        _ => Err(AmcpError::FileNotFound),
    }
}

fn create_consumer(server: &Server, ch: usize, p: &[String]) -> Result<(i32, Box<dyn Consumer>), AmcpError> {
    use crate::config::ConsumerConfig;
    let index = consumer_index(p)?;
    let name = params::get(p, "NAME").map(str::to_string);
    let integer = |key: &str| params::get(p, key).and_then(|v| v.parse::<i32>().ok());
    let config = match p[0].to_uppercase().as_str() {
        "SCREEN" => ConsumerConfig::Screen(ScreenConfig {
            name,
            device: p.get(1).and_then(|d| d.parse().ok()).unwrap_or(0),
            fullscreen: params::has(p, "FULLSCREEN"),
            borderless: params::has(p, "BORDERLESS"),
            key_only: params::has(p, "KEY_ONLY"),
            position: integer("X").zip(integer("Y")),
            size: integer("WIDTH").zip(integer("HEIGHT")).map(|(w, h)| (w.max(1) as u32, h.max(1) as u32)),
            ..Default::default()
        }),
        "NDI" => ConsumerConfig::Ndi(name),
        _ => ConsumerConfig::Audio(params::get(p, "DEVICE_NAME").map(str::to_string)),
    };
    // Um nome NDI não pode existir duas vezes: a saída antiga sai antes.
    server.channels[ch].remove_consumer(index);
    server.create_consumer(ch, &config).map(|c| (index, c)).map_err(|e| {
        crate::log!("erro: {}: {e:#}", p[0]);
        AmcpError::Failed
    })
}

fn save_png(img: &crate::frame::Image, path: &std::path::Path) -> anyhow::Result<()> {
    let mut rgba = Vec::with_capacity(img.data.len());
    for p in img.data.chunks_exact(4) {
        // PNG usa alpha não multiplicado.
        let a = p[3] as u32;
        let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
        rgba.extend([un(p[2]), un(p[1]), un(p[0]), p[3]]);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    image::save_buffer(path, &rgba, img.width as u32, img.height as u32, image::ColorType::Rgba8)?;
    Ok(())
}

fn mixer(property: &str, ch: usize, layer: Option<i32>, mut p: Vec<String>) -> Result<Action, AmcpError> {
    match property {
        "COMMIT" => return act(ch, "202 MIXER OK", |s| s.commit()),
        "CLEAR" => return act(ch, "202 MIXER OK", move |s| s.clear_transforms(layer)),
        "MASTERVOLUME" if p.is_empty() => {
            return Ok(Box::new(move |s| Ok(format!("201 MIXER OK\r\n{}\r\n", s[ch].master_volume))))
        }
        "MASTERVOLUME" => {
            let v = number(&p, 0)?;
            return act(ch, "202 MIXER OK", move |s| s.master_volume = v);
        }
        _ => {}
    }
    let layer = layer.unwrap_or(0);
    let defer = p.last().is_some_and(|l| l.eq_ignore_ascii_case("DEFER"));
    if defer {
        p.pop();
    }
    if p.is_empty() {
        let property = property.to_string();
        let query = move |s: &mut Stages| {
            let value = query(&property, &s[ch].transform(layer)).ok_or(AmcpError::NotImplemented)?;
            Ok(format!("201 MIXER OK\r\n{value}\r\n"))
        };
        return Ok(Box::new(query));
    }

    type Apply = Box<dyn Fn(&mut Transform) + Send>;
    let values = |n: usize| (0..n).map(|i| number(&p, i)).collect::<Result<Vec<f64>, _>>();
    let quad = || values(4).map(|v| [v[0], v[1], v[2], v[3]]);
    // Quantos valores a propriedade usa; duração e tween vêm depois.
    let (used, apply): (usize, Apply) = match property {
        "GRID" => {
            let n: i32 = parse(&p, 0)?;
            if !(1..=32).contains(&n) {
                return Err(AmcpError::BadParameter);
            }
            let (duration, tween) = timing(&p, 1)?;
            let d = 1.0 / n as f64;
            let changes = (0..n * n)
                .map(|i| {
                    let cell = [(i % n) as f64 * d, (i / n) as f64 * d, d, d];
                    let apply = Box::new(move |t: &mut Transform| (t.fill, t.clip) = (cell, cell));
                    Change { layer: i + 1, apply, duration, tween }
                })
                .collect();
            return act(ch, "202 MIXER OK", move |s| s.change(changes, defer));
        }
        "KEYER" | "INVERT" => {
            let on = parse::<i32>(&p, 0)? != 0;
            let key = property == "KEYER";
            let set = move |t: &mut Transform| if key { t.is_key = on } else { t.color.invert = on };
            (usize::MAX, Box::new(set))
        }
        "BLEND" => {
            let blend = Blend::parse(&p[0]).ok_or(AmcpError::BadParameter)?;
            (usize::MAX, Box::new(move |t| t.blend = blend))
        }
        "OPACITY" | "VOLUME" | "BRIGHTNESS" | "SATURATION" | "CONTRAST" | "ROTATION" => {
            let v = number(&p, 0)?;
            let field: fn(&mut Transform) -> &mut f64 = match property {
                "OPACITY" => |t| &mut t.opacity,
                "VOLUME" => |t| &mut t.volume,
                "BRIGHTNESS" => |t| &mut t.color.brightness,
                "SATURATION" => |t| &mut t.color.saturation,
                "CONTRAST" => |t| &mut t.color.contrast,
                _ => |t| &mut t.angle,
            };
            let v = if property == "ROTATION" { v.to_radians() } else { v };
            (1, Box::new(move |t| *field(t) = v))
        }
        "ANCHOR" => {
            let v = values(2)?;
            (2, Box::new(move |t| t.anchor = [v[0], v[1]]))
        }
        "FILL" => {
            let v = quad()?;
            (4, Box::new(move |t| t.fill = v))
        }
        "CLIP" => {
            let v = quad()?;
            (4, Box::new(move |t| t.clip = v))
        }
        "CROP" => {
            let v = quad()?;
            (4, Box::new(move |t| t.crop = v))
        }
        "LEVELS" => {
            let v = values(5)?;
            (5, Box::new(move |t| t.color.levels = std::array::from_fn(|i| v[i])))
        }
        "PERSPECTIVE" => {
            let v = values(8)?;
            (8, Box::new(move |t| t.perspective = std::array::from_fn(|i| v[i])))
        }
        _ => return Err(AmcpError::NotImplemented),
    };
    let (duration, tween) = if used == usize::MAX { (0, Tween::default()) } else { timing(&p, used)? };
    act(ch, "202 MIXER OK", move |s| s.change(vec![Change { layer, apply, duration, tween }], defer))
}

fn timing(p: &[String], i: usize) -> Result<(u32, Tween), AmcpError> {
    let duration = if p.len() > i { parse(p, i)? } else { 0 };
    let tween = match p.get(i + 1) {
        Some(t) => Tween::parse(t).ok_or(AmcpError::BadParameter)?,
        None => Tween::default(),
    };
    Ok((duration, tween))
}

fn query(property: &str, t: &Transform) -> Option<String> {
    let join = |v: &[f64]| v.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
    Some(match property {
        "KEYER" => (t.is_key as u8).to_string(),
        "INVERT" => (t.color.invert as u8).to_string(),
        "BLEND" => t.blend.name().to_string(),
        "OPACITY" => t.opacity.to_string(),
        "VOLUME" => t.volume.to_string(),
        "BRIGHTNESS" => t.color.brightness.to_string(),
        "SATURATION" => t.color.saturation.to_string(),
        "CONTRAST" => t.color.contrast.to_string(),
        "ROTATION" => t.angle.to_degrees().to_string(),
        "ANCHOR" => join(&t.anchor),
        "FILL" => join(&t.fill),
        "CLIP" => join(&t.clip),
        "CROP" => join(&t.crop),
        "LEVELS" => join(&t.color.levels),
        "PERSPECTIVE" => join(&t.perspective),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Option<Command> {
        Command::parse(tokenize(line), 2)
    }

    #[test]
    fn parses_channel_layer_and_subcommands() {
        let c = cmd("cg 1-20 add 1 lower 1").unwrap();
        assert_eq!((c.name, c.channel, c.layer), ("CG ADD", Some(0), Some(20)));
        assert_eq!(c.params, ["1", "lower", "1"]);
        let c = cmd("PLAY 2-10 AMB LOOP").unwrap();
        assert_eq!((c.name, c.channel, c.layer), ("PLAY", Some(1), Some(10)));
        assert_eq!(cmd("CLEAR 1").unwrap().layer, None);
        assert_eq!(cmd("INFO 1").unwrap().channel, Some(0));
        assert_eq!(cmd("INFO PATHS").unwrap().name, "INFO PATHS");
    }

    #[test]
    fn rejects_unknown_channels_and_short_commands() {
        assert_eq!(cmd("PLAY 3-1 AMB"), None);
        assert_eq!(cmd("PLAY 0-1 AMB"), None);
        assert_eq!(cmd("CG 1 ADD 1"), None);
        assert_eq!(cmd("NOPE"), None);
        assert_eq!(cmd("CLS").unwrap().channel, None);
    }

    #[test]
    fn update_escapes_like_the_original() {
        assert_eq!(update_call(r#"{"a":"x"}"#), r#"update("{\"a\":\"x\"}")"#);
        assert_eq!(update_call("<a>\n\\</a>"), r#"update("<a>\n\\</a>")"#);
    }

    #[test]
    fn mixer_applies_and_answers() {
        let mut p = tokenize("0.5 25 easeinsine");
        assert_eq!(timing(&p, 1).unwrap(), (25, Tween::parse("easeinsine").unwrap()));
        p[1] = "x".into();
        assert_eq!(timing(&p, 1), Err(AmcpError::BadParameter));
        assert_eq!(query("FILL", &Transform::default()).unwrap(), "0 0 1 1");
        assert!(mixer("CHROMA", 0, None, vec!["GREEN".into()]).is_err());
        assert!(mixer("FILL", 0, None, vec!["1".into()]).is_err());
    }
}
