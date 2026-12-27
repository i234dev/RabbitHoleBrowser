//! Android's GPU process: a service of the package, in a process of its own
//! (`:gpu`), that the browser binds when a page's WebGL first asks. Renderers
//! are isolated and may not touch the GPU. Off unless
//! `debug.rabbithole.webgl_gpu` is 1.
//!
//! The process has the browser's user id, so what runs there matters: only the
//! library's own entry point below, never the browser's start. It opens no
//! profile, no network and no file but its own memory counts.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::JClass;
use jni::{jni_sig, jni_str, EnvUnowned, JValue};
use rabbithole_webgl::client::Client;
use rabbithole_webgl::trace::Create;
use rabbithole_webgl::{gles, Context};

use super::gpu::{limit_memory, serve, Host};
use super::gpu_link::{Link, QueuedLink};
use super::transport::Channel;
use crate::gui::{android::with_activity, memlog};

// ---------------------------------------------------------------- the browser

/// Whether renderers are told that they may ask. Read once: a renderer started
/// before a change would not agree with the browser.
pub(super) fn offered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::lab::isolated_browser()
            && !super::host::private_session()
            && memlog::system_property("debug.rabbithole.webgl_gpu") == "1"
    })
}

struct Binding(i32);

impl Drop for Binding {
    fn drop(&mut self) {
        let _ = with_activity(|env, activity| {
            env.call_method(activity, jni_str!("unbindGpu"), jni_sig!("(I)V"), &[JValue::Int(self.0)]).map(|_| ())
        });
    }
}

fn launch(end: OwnedFd) -> io::Result<Box<dyn Send>> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed) as i32;
    // Java duplicates the descriptor before it returns, and binds afterwards.
    let bound = with_activity(|env, activity| {
        env.call_method(activity, jni_str!("bindGpu"), jni_sig!("(II)Z"), &[JValue::Int(id), JValue::Int(end.as_raw_fd())])?.z()
    });
    if bound != Some(true) {
        return Err(io::Error::other("the service cannot be bound"));
    }
    Ok(Box::new(Binding(id)))
}

pub(super) fn open(renderer: u32, site: &str, lost: bool) -> Option<OwnedFd> {
    static HOST: OnceLock<Arc<Host>> = OnceLock::new();
    HOST.get_or_init(|| Host::new(Box::new(launch))).open(renderer.into(), site, lost)
}

// --------------------------------------------------------------- the renderer

static ALLOWED: AtomicBool = AtomicBool::new(false);

/// The browser's `Hello` says that this process may ask.
pub(super) fn allow() {
    ALLOWED.store(true, Ordering::Relaxed);
}

/// The connection every page thread of this process shares while any of their
/// contexts lives.
struct Shared {
    client: Weak<Client>,
    broken: Arc<AtomicBool>,
}

fn connect() -> Option<Arc<Client>> {
    static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    let last = shared.take();
    let mut lost = false;
    if let Some(last) = last {
        lost = last.broken.load(Ordering::Relaxed);
        if let Some(client) = last.client.upgrade().filter(|c| !lost && !c.is_dead()) {
            *shared = Some(last);
            return Some(client);
        }
    }
    let link = Link::renderer(super::renderer::open_gpu(lost)?).ok()?;
    let broken = link.broken();
    let client = Client::new(Box::new(QueuedLink::new(link).ok()?));
    *shared = Some(Shared { client: Arc::downgrade(&client), broken });
    Some(client)
}

/// WebGL contexts made on this thread ask for the GPU process, if it is offered.
pub(crate) fn connect_this_thread() {
    if ALLOWED.load(Ordering::Relaxed) {
        rabbithole_engine::script::webgl_gpu::set_connector(Some(Box::new(connect)));
    }
}

// ------------------------------------------------------------ the GPU process

/// Not `exit`: that runs destructors other threads still need, and nothing is
/// left to be written here.
fn leave(code: i32) -> ! {
    // SAFETY: ends the process without running any more of its code.
    unsafe { libc::_exit(code) }
}

fn stuck() {
    log::error!("webgl gpu process: the driver does not answer");
    leave(75);
}

fn over_memory() {
    log::error!("webgl gpu process: too much memory");
    leave(76);
}

fn context(create: &Create) -> Option<Context> {
    match gles::context(create.width, create.height, create.version == 2, gles::Options::default()) {
        Ok(context) => Some(context),
        Err(why) => {
            log::warn!("webgl on the gpu: {why}");
            None
        }
    }
}

/// Called once on a Binder thread of the service. Java keeps the descriptor
/// and closes it.
#[no_mangle]
pub extern "system" fn Java_dev_i234_rabbithole_GpuService_startGpuNative<'l>(mut env: EnvUnowned<'l>, _class: JClass<'l>, fd: i32) -> bool {
    env.with_env(|_| -> jni::errors::Result<bool> {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if fd < 0 || STARTED.swap(true, Ordering::SeqCst) {
            return Ok(false);
        }
        // SAFETY: this command takes a minimum fd and rejects a closed one.
        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duplicate < 0 {
            return Ok(false);
        }
        // SAFETY: fcntl returned a new descriptor owned by this call.
        let Ok(control) = Channel::from_owned_fd(unsafe { OwnedFd::from_raw_fd(duplicate) }) else { return Ok(false) };
        let run = move || {
            android_logger::init_once(
                android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("RabbitHole"),
            );
            memlog::choose_allocator();
            // SAFETY: takes only integers; what is not known is refused.
            let bare = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } == 0;
            if !bare || !limit_memory(over_memory) {
                log::error!("webgl gpu process: its limits cannot be set");
                leave(77);
            }
            log::info!("webgl gpu process {}", std::process::id());
            leave(std::panic::catch_unwind(|| serve(control, context, stuck)).unwrap_or(3));
        };
        Ok(std::thread::Builder::new().name("rh-gpu".into()).stack_size(1 << 20).spawn(run).is_ok())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
