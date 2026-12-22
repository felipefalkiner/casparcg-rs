//! Saída NDI. A biblioteca é carregada em tempo de execução, se estiver instalada.

use crate::channel::{Consumer, Output};
use crate::frame::CHANNELS;
use crate::SAMPLE_RATE;
use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Sender, TrySendError};
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::PathBuf;
use std::sync::OnceLock;

// Estruturas de Processing.NDI.*.h (SDK 6).
#[repr(C)]
struct SendCreate {
    name: *const c_char,
    groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

#[repr(C)]
struct VideoFrame {
    xres: c_int,
    yres: c_int,
    four_cc: u32,
    frame_rate_n: c_int,
    frame_rate_d: c_int,
    aspect: f32,
    format: c_int,
    timecode: i64,
    data: *const u8,
    stride: c_int,
    metadata: *const c_char,
    timestamp: i64,
}

#[repr(C)]
struct AudioFrame32f {
    sample_rate: c_int,
    channels: c_int,
    samples: c_int,
    timecode: i64,
    data: *const f32,
}

const FOURCC_BGRA: u32 = u32::from_le_bytes(*b"BGRA");
const PROGRESSIVE: c_int = 1;
const SYNTHESIZE: i64 = i64::MAX;

type Instance = *mut c_void;

struct Api {
    create: unsafe extern "C" fn(*const SendCreate) -> Instance,
    destroy: unsafe extern "C" fn(Instance),
    video: unsafe extern "C" fn(Instance, *const VideoFrame),
    audio: unsafe extern "C" fn(Instance, *const AudioFrame32f),
    _library: Library,
}

fn candidates() -> Vec<PathBuf> {
    let name = if cfg!(target_os = "macos") {
        "libndi.dylib"
    } else if cfg!(windows) {
        "Processing.NDI.Lib.x64.dll"
    } else {
        "libndi.so.6"
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())) {
        dirs.push(dir);
    }
    for var in ["NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5"] {
        dirs.extend(std::env::var_os(var).map(PathBuf::from));
    }
    if cfg!(target_os = "macos") {
        dirs.push("/usr/local/lib".into());
        dirs.push("/opt/homebrew/lib".into());
        dirs.push("/Library/NDI SDK for Apple/lib/macOS".into());
    }
    let mut files: Vec<PathBuf> = dirs.into_iter().map(|d| d.join(name)).filter(|p| p.is_file()).collect();
    // Os aplicativos do NDI Tools trazem a própria cópia.
    if cfg!(target_os = "macos") {
        for app in std::fs::read_dir("/Applications").into_iter().flatten().flatten() {
            if !app.file_name().to_string_lossy().starts_with("NDI") {
                continue;
            }
            let frameworks = app.path().join("Contents/Frameworks");
            for f in std::fs::read_dir(frameworks).into_iter().flatten().flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                if n.starts_with("libndi") && n.ends_with(".dylib") {
                    files.push(f.path());
                }
            }
        }
    }
    files.push(name.into()); // caminho padrão do sistema
    files
}

fn load() -> Result<Api> {
    let mut last = None;
    for path in candidates() {
        // SAFETY: biblioteca NDI oficial; as assinaturas seguem os cabeçalhos do SDK.
        let attempt = unsafe {
            Library::new(&path).and_then(|lib| {
                let init: unsafe extern "C" fn() -> bool = *lib.get(b"NDIlib_initialize\0")?;
                let api = Api {
                    create: *lib.get(b"NDIlib_send_create\0")?,
                    destroy: *lib.get(b"NDIlib_send_destroy\0")?,
                    video: *lib.get(b"NDIlib_send_send_video_v2\0")?,
                    audio: *lib.get(b"NDIlib_util_send_send_audio_interleaved_32f\0")?,
                    _library: lib,
                };
                Ok((init(), api))
            })
        };
        match attempt {
            Ok((true, api)) => {
                crate::log!("NDI: {}", path.display());
                return Ok(api);
            }
            Ok((false, _)) => bail!("esta CPU não é compatível com o NDI"),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap()).context("biblioteca NDI não encontrada; instale o runtime de https://ndi.video/tools/")
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow::anyhow!("{e}"))
}

pub struct NdiConsumer {
    frames: Sender<Output>,
}

impl NdiConsumer {
    pub fn new(name: &str) -> Result<NdiConsumer> {
        let api = api()?;
        let c_name = CString::new(name).context("nome NDI inválido")?;
        let settings =
            SendCreate { name: c_name.as_ptr(), groups: std::ptr::null(), clock_video: false, clock_audio: false };
        // SAFETY: `settings` e o nome vivem durante a chamada, que copia ambos.
        let instance = unsafe { (api.create)(&settings) };
        if instance.is_null() {
            bail!("o NDI recusou a fonte \"{name}\" (nome já em uso?)");
        }
        crate::log!("NDI: transmitindo \"{name}\"");
        // Ponteiro como inteiro para poder ir à thread; só ela usa a instância.
        let instance = instance as usize;
        let (tx, rx) = bounded::<Output>(4);
        std::thread::spawn(move || {
            for frame in rx {
                send(api, instance as Instance, &frame);
            }
            // SAFETY: a instância é válida e ninguém mais a usa.
            unsafe { (api.destroy)(instance as Instance) };
        });
        Ok(NdiConsumer { frames: tx })
    }
}

fn send(api: &Api, instance: Instance, frame: &Output) {
    let audio = AudioFrame32f {
        sample_rate: SAMPLE_RATE as c_int,
        channels: CHANNELS as c_int,
        samples: (frame.audio.len() / CHANNELS) as c_int,
        timecode: SYNTHESIZE,
        data: frame.audio.as_ptr(),
    };
    let img = &frame.image;
    let video = VideoFrame {
        xres: img.width as c_int,
        yres: img.height as c_int,
        four_cc: FOURCC_BGRA,
        frame_rate_n: frame.format.fps_n as c_int,
        frame_rate_d: frame.format.fps_d as c_int,
        aspect: img.width as f32 / img.height as f32,
        format: PROGRESSIVE,
        timecode: SYNTHESIZE,
        data: img.data.as_ptr(),
        stride: (img.width * 4) as c_int,
        metadata: std::ptr::null(),
        timestamp: 0,
    };
    // SAFETY: os ponteiros valem durante as chamadas, que são síncronas.
    unsafe {
        (api.audio)(instance, &audio);
        (api.video)(instance, &video);
    }
}

impl Consumer for NdiConsumer {
    fn name(&self) -> &'static str {
        "ndi"
    }
    fn send(&mut self, frame: &Output) -> bool {
        // Se a rede não acompanha, perde quadros em vez de atrasar o canal.
        !matches!(self.frames.try_send(frame.clone()), Err(TrySendError::Disconnected(_)))
    }
}
