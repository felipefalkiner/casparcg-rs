//! Envio do estado dos canais por OSC, usado pelos clientes para os contadores de tempo.

use crate::state::{State, Value};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub struct Osc {
    socket: Option<UdpSocket>,
    /// Dono da inscrição (conexão AMCP, ou 0 para as fixas) e destino.
    targets: Mutex<Vec<(u64, SocketAddr)>>,
    active: AtomicBool,
}

impl Osc {
    pub fn new() -> Osc {
        let socket = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.set_nonblocking(true).map(|_| s)).ok();
        Osc { socket, targets: Default::default(), active: AtomicBool::new(false) }
    }

    pub fn has_targets(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn subscribe(&self, owner: u64, addr: SocketAddr) {
        self.update(|t| {
            if !t.contains(&(owner, addr)) {
                t.push((owner, addr));
            }
        });
    }

    pub fn unsubscribe(&self, owner: u64, port: Option<u16>) {
        self.update(|t| t.retain(|(o, a)| *o != owner || port.is_some_and(|p| a.port() != p)));
    }

    fn update(&self, f: impl FnOnce(&mut Vec<(u64, SocketAddr)>)) {
        let mut targets = self.targets.lock().unwrap();
        f(&mut targets);
        self.active.store(!targets.is_empty(), Ordering::Relaxed);
    }

    pub fn send(&self, channel: usize, state: &State) {
        let Some(socket) = &self.socket else { return };
        let mut addrs: Vec<SocketAddr> = self.targets.lock().unwrap().iter().map(|t| t.1).collect();
        addrs.sort();
        addrs.dedup();
        for bundle in bundles(channel, state) {
            for addr in &addrs {
                let _ = socket.send_to(&bundle, addr);
            }
        }
    }
}

/// Divide o estado em pacotes de cerca de 2 KB, como o original.
fn bundles(channel: usize, state: &State) -> Vec<Vec<u8>> {
    const HEADER: &[u8] = b"#bundle\0\0\0\0\0\0\0\0\x01";
    let mut out: Vec<Vec<u8>> = Vec::new();
    for (path, values) in &state.0 {
        let msg = message(&format!("/channel/{channel}/{path}"), values);
        if out.last().is_none_or(|b| b.len() >= 2048) {
            out.push(HEADER.to_vec());
        }
        let bundle = out.last_mut().unwrap();
        bundle.extend((msg.len() as u32).to_be_bytes());
        bundle.extend(msg);
    }
    out
}

fn message(path: &str, values: &[Value]) -> Vec<u8> {
    fn string(out: &mut Vec<u8>, s: &str) {
        out.extend(s.bytes().filter(|b| *b != 0));
        out.push(0);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    let mut out = Vec::new();
    string(&mut out, path);
    let tags: String = values
        .iter()
        .map(|v| match v {
            Value::Bool(true) => 'T',
            Value::Bool(false) => 'F',
            Value::Int(_) => 'h',
            Value::Float(_) => 'f',
            Value::Str(_) => 's',
        })
        .collect();
    string(&mut out, &format!(",{tags}"));
    for v in values {
        match v {
            Value::Bool(_) => {}
            Value::Int(i) => out.extend(i.to_be_bytes()),
            Value::Float(f) => out.extend((*f as f32).to_be_bytes()),
            Value::Str(s) => string(&mut out, s),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_aligned_messages() {
        let m = message("/a/time", &[Value::Float(1.0), Value::Str("abcd".into()), Value::Bool(true)]);
        assert_eq!(m, b"/a/time\0,fsT\0\0\0\0\x3f\x80\0\0abcd\0\0\0\0");
    }
}
