//! The GPU process: how the browser starts it and gives it connections
//! ([`Host`]), and what runs inside ([`serve`]). See docs/webgl.md.
//!
//! The browser starts it when a renderer first asks, makes a socket pair for
//! each connection and keeps neither end. One process serves every renderer;
//! each connection has a thread of its own there, and each WebGL context a GPU
//! context of its own. A driver that hangs or takes memory without end is met
//! by ending the process: the pages get `webglcontextlost` and go on in
//! software, and the browser counts, so that a site (or the whole session)
//! that keeps losing it draws in software from then on.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rabbithole_webgl::service::{Budgets, TimerWatchdog, STACK_BYTES};
use rabbithole_webgl::trace::Create;
use rabbithole_webgl::Context;

use super::gpu_link::Link;
#[cfg(test)]
use super::gpu_link::QueuedLink;
use super::transport::Channel;

/// Browser to GPU process: a connection, its number and its end.
const CONNECT: u8 = 1;
/// GPU process to browser: it is running.
const READY: u8 = 1;
/// GPU process to browser: the connection with this number is over.
const ENDED: u8 = 2;

/// Connections of all renderers, and of one. A renderer needs a second only
/// while the first is ending.
const MAX_CONNECTIONS: usize = 8;
const MAX_PER_RENDERER: usize = 2;
/// Losses after which a site, and processes after which the session, stay in
/// software.
const MAX_SITE_LOSSES: u32 = 2;
const MAX_DEATHS: u32 = 3;
/// Sites whose losses are remembered; past this, one that loses stays in software.
const MAX_SITES: usize = 1024;
/// How long the process may take to start, and stays with nothing to do.
const START_LIMIT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(30);
/// Longest single command. A wait for the GPU ends sooner, and loses only the
/// context that waited; the renderer waits longer than this.
const STUCK: Duration = Duration::from_secs(5);

/// Only Android has a log of ours to write to.
macro_rules! note {
    ($($text:tt)*) => {{
        #[cfg(target_os = "android")]
        log::warn!($($text)*);
        #[cfg(not(target_os = "android"))]
        let _ = format_args!($($text)*);
    }};
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- the browser

/// Starts the process with its end of the control socket. What is returned
/// ends the process when dropped.
type Launcher = Box<dyn Fn(OwnedFd) -> io::Result<Box<dyn Send>> + Send + Sync>;

struct Running {
    generation: u64,
    control: Arc<Channel>,
    ready: bool,
    /// The renderer of each connection.
    connections: HashMap<u64, u64>,
    /// Since when it has none, and whether a timer watches that.
    idle_since: Instant,
    timer: bool,
    _process: Box<dyn Send>,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    generations: u64,
    next: u64,
    deaths: u32,
    losses: HashMap<String, u32>,
}

/// The browser's hold on the GPU process.
pub(crate) struct Host {
    state: Mutex<State>,
    launch: Launcher,
    start_limit: Duration,
    idle: Duration,
}

impl Host {
    pub fn new(launch: Launcher) -> Arc<Self> {
        Self::with_limits(launch, START_LIMIT, IDLE)
    }

    fn with_limits(launch: Launcher, start_limit: Duration, idle: Duration) -> Arc<Self> {
        Arc::new(Self { state: Mutex::default(), launch, start_limit, idle })
    }

    /// The renderer's end of a new connection; None: it draws in software.
    /// `lost`: its last connection broke. A renderer can lie about that, and
    /// gains nothing: the deaths of the process are counted here.
    pub fn open(self: &Arc<Self>, renderer: u64, site: &str, lost: bool) -> Option<OwnedFd> {
        let mut state = lock(&self.state);
        if lost {
            if state.losses.len() < MAX_SITES || state.losses.contains_key(site) {
                *state.losses.entry(site.to_owned()).or_default() += 1;
            } else {
                return None;
            }
        }
        if state.deaths >= MAX_DEATHS || state.losses.get(site).is_some_and(|n| *n >= MAX_SITE_LOSSES) {
            return None;
        }
        if state.running.is_none() {
            match self.start(&mut state) {
                Ok(running) => state.running = Some(running),
                Err(e) => {
                    state.deaths += 1;
                    note!("webgl gpu process not started: {e}");
                    return None;
                }
            }
        }
        state.next += 1;
        let id = state.next;
        let running = state.running.as_mut()?;
        if running.connections.len() >= MAX_CONNECTIONS || running.connections.values().filter(|r| **r == renderer).count() >= MAX_PER_RENDERER {
            return None;
        }
        let (ours, theirs) = UnixStream::pair().ok()?;
        running.control.send(CONNECT, &id.to_le_bytes(), &[theirs.as_fd()]).ok()?;
        running.connections.insert(id, renderer);
        Some(ours.into())
    }

    fn start(self: &Arc<Self>, state: &mut State) -> io::Result<Running> {
        state.generations += 1;
        let generation = state.generations;
        let (ours, theirs) = UnixStream::pair()?;
        let control = Arc::new(Channel::from_stream(ours)?);
        let process = (self.launch)(theirs.into())?;
        let (host, channel) = (self.clone(), control.clone());
        std::thread::Builder::new().name("gpu-control".into()).spawn(move || host.listen(generation, &channel))?;
        let host = self.clone();
        self.after(self.start_limit, move || {
            let late = lock(&host.state).running.as_ref().filter(|r| r.generation == generation && !r.ready).map(|r| r.control.clone());
            if let Some(control) = late {
                note!("webgl gpu process did not start in time");
                control.shutdown();
            }
        })?;
        Ok(Running { generation, control, ready: false, connections: HashMap::new(), idle_since: Instant::now(), timer: false, _process: process })
    }

    fn after(&self, wait: Duration, then: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let timer = move || {
            std::thread::sleep(wait);
            then();
        };
        std::thread::Builder::new().name("gpu-timer".into()).stack_size(256 << 10).spawn(timer).map(|_| ())
    }

    /// Hears the process until it is gone.
    fn listen(self: &Arc<Self>, generation: u64, control: &Channel) {
        while let Ok(Some(message)) = control.recv() {
            let number = <[u8; 8]>::try_from(&message.payload[..]).map(u64::from_le_bytes);
            let mut state = lock(&self.state);
            let Some(running) = state.running.as_mut().filter(|r| r.generation == generation) else { return };
            match (message.kind, number) {
                (READY, Err(_)) if message.payload.is_empty() && !running.ready => running.ready = true,
                (ENDED, Ok(id)) if running.connections.remove(&id).is_some() => {
                    if running.connections.is_empty() {
                        running.idle_since = Instant::now();
                        // One timer, however often a page comes and goes.
                        if !running.timer {
                            let host = self.clone();
                            running.timer = self.after(self.idle, move || host.close_idle(generation)).is_ok();
                        }
                    }
                }
                _ => break,
            }
            if !message.fds.is_empty() {
                break;
            }
        }
        let mut state = lock(&self.state);
        if state.running.as_ref().is_some_and(|r| r.generation == generation) {
            state.deaths += 1;
            note!("webgl gpu process lost ({} of {MAX_DEATHS})", state.deaths);
            let gone = state.running.take();
            drop(state);
            drop(gone);
        }
    }

    fn close_idle(&self, generation: u64) {
        loop {
            let mut state = lock(&self.state);
            let Some(running) = state.running.as_mut().filter(|r| r.generation == generation) else { return };
            if !running.connections.is_empty() {
                running.timer = false;
                return;
            }
            let left = self.idle.saturating_sub(running.idle_since.elapsed());
            if left.is_zero() {
                let done = state.running.take();
                drop(state);
                if let Some(done) = done {
                    done.control.shutdown();
                }
                return;
            }
            drop(state);
            std::thread::sleep(left);
        }
    }
}

// ---------------------------------------------------------------- the process

/// Makes the context for a page's request, on the connection's own thread.
type Factory = fn(&Create) -> Option<Context>;

/// Tells the browser that a connection is over, whatever ended it.
struct Ending {
    control: Arc<Channel>,
    id: u64,
}
impl Drop for Ending {
    fn drop(&mut self) {
        let _ = self.control.send(ENDED, &self.id.to_le_bytes(), &[]);
    }
}

/// Runs the GPU process until the browser closes its end; the exit code.
/// `stuck` is called when a command does not come back.
pub(crate) fn serve(control: Channel, mut make: Factory, stuck: fn()) -> i32 {
    let control = Arc::new(control);
    let budgets = Arc::new(Budgets::default());
    if control.send(READY, &[], &[]).is_err() {
        return 1;
    }
    loop {
        let message = match control.recv() {
            Ok(Some(message)) => message,
            Ok(None) => return 0,
            Err(_) => return 1,
        };
        let (Ok(id), 1, CONNECT) = (<[u8; 8]>::try_from(&message.payload[..]), message.fds.len(), message.kind) else { return 3 };
        let ending = Ending { control: control.clone(), id: u64::from_le_bytes(id) };
        // Refused before anything is made for it.
        let Some(place) = budgets.connect() else { continue };
        let budgets = budgets.clone();
        let Some(mut link) = message.fds.into_iter().next().and_then(|fd| Link::service(fd).ok()) else { continue };
        let Some(watchdog) = TimerWatchdog::new(STUCK, stuck) else { continue };
        let serve = move || {
            let (_ending, _place) = (ending, place);
            let end = rabbithole_webgl::service::run(&mut link, &mut make, &budgets, &watchdog);
            note!("webgl gpu connection over: {end:?}");
        };
        if std::thread::Builder::new().name("webgl-service".into()).stack_size(STACK_BYTES).spawn(serve).is_err() {
            note!("webgl gpu connection refused: no thread");
        }
    }
}

/// Address space the process may add to what it has when it starts, beside the
/// stacks of its connections.
#[cfg(any(target_os = "android", test))]
const MORE_ADDRESSES: u64 = 3 << 30;
/// Private memory it may have. A driver's compiler has been seen to take all a
/// phone has for one small shader; an allocation that fails ends the process,
/// but the phone is in trouble long before the addresses run out.
#[cfg(any(target_os = "android", test))]
const MAX_PRIVATE: u64 = 1 << 30;

/// (all addresses, private resident memory) in bytes, from `/proc/self/statm`.
#[cfg(any(target_os = "android", test))]
fn memory_use(statm: &str, page: u64) -> Option<(u64, u64)> {
    let mut fields = statm.split_ascii_whitespace().map(|f| f.parse::<u64>().ok());
    let (size, resident, shared) = (fields.next()??, fields.next()??, fields.next()??);
    Some((size.checked_mul(page)?, resident.saturating_sub(shared).checked_mul(page)?))
}

/// Limits the memory of this process for good, before the driver is loaded.
/// `over` is called when it has more than its share. False: they are not in
/// force, and the process must not go on.
#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
pub(crate) fn limit_memory(over: fn()) -> bool {
    // SAFETY: no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    let read = move || memory_use(&std::fs::read_to_string("/proc/self/statm").ok()?, page);
    let Some((addresses, _)) = read() else { return false };
    let most = addresses + MORE_ADDRESSES + (MAX_CONNECTIONS * STACK_BYTES) as u64;
    let limit = libc::rlimit { rlim_cur: most as _, rlim_max: most as _ };
    // SAFETY: a valid rlimit; it can be lowered without privileges.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
        return false;
    }
    let watch = move || loop {
        if read().is_none_or(|(_, private)| private > MAX_PRIVATE) {
            over();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    std::thread::Builder::new().name("gpu-memory".into()).stack_size(256 << 10).spawn(watch).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_webgl::client::{Client, Remote};
    use rabbithole_webgl::command::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn software(create: &Create) -> Option<Context> {
        create.context().ok()
    }

    /// Stands for the process: its loop on a thread, or nobody there.
    #[derive(Default)]
    struct Fake {
        started: AtomicUsize,
        ended: Arc<AtomicUsize>,
        /// The browser's view of the process's end, to kill it.
        control: Mutex<Option<UnixStream>>,
        mute: bool,
    }

    fn host(fake: &Arc<Fake>, start_limit: Duration, idle: Duration) -> Arc<Host> {
        let fake = fake.clone();
        let launch = move |fd: OwnedFd| -> io::Result<Box<dyn Send>> {
            fake.started.fetch_add(1, Ordering::SeqCst);
            let stream = UnixStream::from(fd);
            *lock(&fake.control) = Some(stream.try_clone()?);
            if !fake.mute {
                let (channel, ended) = (Channel::from_stream(stream)?, fake.ended.clone());
                std::thread::spawn(move || {
                    serve(channel, software, || {});
                    ended.fetch_add(1, Ordering::SeqCst);
                });
            }
            Ok(Box::new(()))
        };
        Host::with_limits(Box::new(launch), start_limit, idle)
    }
    const LONG: Duration = Duration::from_secs(60);

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn kill(fake: &Fake, host: &Host) {
        lock(&fake.control).take().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
        until("the browser learns of it", || lock(&host.state).running.is_none());
    }
    fn client(fd: OwnedFd) -> Arc<Client> {
        Client::new(Box::new(QueuedLink::new(Link::renderer(fd).unwrap()).unwrap()))
    }
    fn context(client: &Arc<Client>) -> (Context, Remote) {
        client.create(&Create { width: 8, height: 8, version: 1, alpha: true, depth: true, stencil: false, premultiplied: true, preserve: false }).unwrap()
    }
    fn draws((context, remote): &mut (Context, Remote)) -> bool {
        remote.execute(context, Command::ClearColor([0.0, 1.0, 0.0, 1.0])).is_ok()
            && remote.execute(context, Command::Clear(0x4000)).is_ok()
            && remote.present(context, true).is_ok_and(|p| p.is_some_and(|p| p[..4] == [0, 255, 0, 255]))
    }

    #[test]
    fn renderers_share_the_process_and_it_ends_when_idle() {
        let fake = Arc::new(Fake::default());
        let host = host(&fake, LONG, Duration::from_millis(100));
        let (a, b) = (client(host.open(1, "a", false).unwrap()), client(host.open(2, "b", false).unwrap()));
        let (mut one, mut two) = (context(&a), context(&b));
        assert!(draws(&mut one) && draws(&mut two) && draws(&mut one));
        assert_eq!(fake.started.load(Ordering::SeqCst), 1);
        drop((one, a));
        // Something is left: it stays.
        std::thread::sleep(Duration::from_millis(300));
        assert!(draws(&mut two));
        drop((two, b));
        until("an idle process ends", || fake.ended.load(Ordering::SeqCst) == 1);
        assert!(lock(&host.state).running.is_none());
        // That was no death, and the next one starts it again.
        assert_eq!(lock(&host.state).deaths, 0);
        assert!(draws(&mut context(&client(host.open(1, "a", false).unwrap()))));
        assert_eq!(fake.started.load(Ordering::SeqCst), 2);
    }

    // Not on macOS: a connection whose descriptor its sender closed before it
    // was received never shows its end there. The process only runs on Android.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_renderer_gets_two_connections_and_all_get_eight() {
        let fake = Arc::new(Fake::default());
        let host = host(&fake, LONG, LONG);
        let mut open: Vec<_> = (0..8).map(|i| host.open(i / 2, "s", false).unwrap()).collect();
        assert!(host.open(9, "s", false).is_none());
        // One ends, and only another renderer may take its place.
        drop(open.remove(0));
        until("a closed connection is given back", || lock(&host.state).running.as_ref().unwrap().connections.len() == 7);
        assert!(host.open(3, "s", false).is_none());
        open.push(host.open(9, "s", false).unwrap());
        assert_eq!(fake.started.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_site_that_loses_it_twice_and_a_session_with_three_deaths_draw_in_software() {
        let fake = Arc::new(Fake::default());
        let host = host(&fake, LONG, LONG);
        let first = client(host.open(1, "a", false).unwrap());
        let mut lost = context(&first);
        assert!(draws(&mut lost));
        kill(&fake, &host);
        // The process took the connection with it; this one is only a thread.
        first.shut_down();
        assert!(!draws(&mut lost));
        assert!(host.open(1, "a", true).is_some());
        assert!(host.open(1, "a", true).is_none());
        assert!(host.open(5, "a", false).is_none());
        // Another site goes on, until the session has had enough.
        for deaths in 2..=3 {
            assert!(host.open(2, "b", false).is_some());
            kill(&fake, &host);
            assert_eq!(lock(&host.state).deaths, deaths);
        }
        assert!(host.open(2, "b", false).is_none());
        assert_eq!(fake.started.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_process_that_never_starts_counts_and_lets_the_page_go() {
        let fake = Arc::new(Fake { mute: true, ..Default::default() });
        let host = host(&fake, Duration::from_millis(100), LONG);
        let client = client(host.open(1, "a", false).unwrap());
        until("it is given up", || lock(&host.state).deaths == 1);
        lock(&fake.control).take();
        let refused = client.create(&Create { width: 8, height: 8, version: 1, alpha: true, depth: true, stencil: false, premultiplied: true, preserve: false });
        assert!(refused.is_err() && client.is_dead());
        // Nor one that cannot be launched at all.
        let host = Host::new(Box::new(|_| Err(io::Error::other("no"))));
        for deaths in [1, 2, 3, 3] {
            assert!(host.open(1, "a", false).is_none());
            assert_eq!(lock(&host.state).deaths, deaths);
        }
    }

    #[test]
    fn neither_side_of_the_control_socket_believes_nonsense() {
        // The process sends what it may not.
        for (kind, payload) in [(ENDED, &[1u8, 0, 0, 0, 0, 0, 0, 0][..]), (ENDED, &[]), (9, &[]), (READY, &[1])] {
            let fake = Arc::new(Fake { mute: true, ..Default::default() });
            let host = host(&fake, LONG, LONG);
            // Connection 1 is there: only number 2 below is unknown.
            let _open = host.open(1, "a", false).unwrap();
            let end = Channel::from_stream(lock(&fake.control).as_ref().unwrap().try_clone().unwrap()).unwrap();
            let mut payload = payload.to_vec();
            if payload.len() == 8 {
                payload[0] = 2;
            }
            end.send(kind, &payload, &[]).unwrap();
            until("it is given up", || lock(&host.state).deaths == 1);
        }
        // The browser is trusted, and still nothing panics.
        for (kind, payload) in [(CONNECT, &[0u8; 8][..]), (CONNECT, &[]), (7, &[0; 8])] {
            let (browser, process) = Channel::pair().unwrap();
            browser.send(kind, payload, &[]).unwrap();
            assert_eq!(serve(process, software, || {}), 3);
        }
    }

    #[test]
    fn memory_is_counted_and_what_cannot_be_read_is_not() {
        assert_eq!(memory_use("1000 300 100 5 0 6 0\n", 4096), Some((4_096_000, 819_200)));
        assert_eq!(memory_use("1000 100 300 5 0 6 0", 4096), Some((4_096_000, 0)));
        for bad in ["", "1 2", "a b c", "-1 2 3", "18446744073709551615 1 1"] {
            assert_eq!(memory_use(bad, 4096), None, "{bad}");
        }
    }
}
