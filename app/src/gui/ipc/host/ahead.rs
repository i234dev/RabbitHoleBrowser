//! The process for the site a navigation goes to, started while the browser
//! waits for its answer (see [`super::early`]): starting one takes about as
//! long as a fast server does.
//!
//! It is held by an entry that is no tab's and hears nothing. The tab joins it
//! as it would the process of another tab of that site. If none does (a
//! download, a redirect to a third site, the user stops) it ends.

use super::*;

/// The tab id of the entries that hold a process for a navigation.
pub(super) const NO_TAB: u64 = u64::MAX;

/// How many there may be at once that no tab has joined. One that is not
/// wanted any more counts until it has ended, so that no page can have the
/// browser start them faster than they go.
const MOST: usize = 2;

pub(crate) struct Ahead {
    host: Arc<Host>,
    process: Arc<Process>,
    id: u64,
    place: Option<Place>,
}

/// One of the [`MOST`].
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(of: &Arc<AtomicUsize>) -> Option<Place> {
        of.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MOST).then_some(n + 1)).ok()?;
        Some(Place(of.clone()))
    }
}

impl Drop for Place {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
}

/// Is `url` worth a process before its answer? Most plain `http` addresses
/// answer with their `https` one, another site.
pub(crate) fn worth(url: &Url) -> bool {
    rabbithole_engine::net::cookies::is_secure_url(url)
}

/// How many there are now, those on their way out included.
#[cfg(test)]
pub(crate) fn alive() -> usize { host().ahead.load(Ordering::SeqCst) }

/// Start a process for the site `key`, or hold the one there is. None: there
/// is no room to spare, or tabs do not share processes by site.
pub(crate) fn start(key: String, mut config: ContentConfig) -> Option<Ahead> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let host = host();
    if host.model != ProcessModel::Site || !(key.starts_with("https://") || key.starts_with("http://")) { return None; }
    config.site = Some(key.clone());
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let entry = tab_entry(&config, Arc::new(|_, _, _| {}), Arc::default());
    let mut procs = lock(&host.procs);
    procs.retain(|p| !p.closing.load(Ordering::SeqCst));
    let slots: Vec<_> = procs.iter().map(|p| p.slot()).collect();
    let mut place = None;
    let process = match admission::choose(&slots, Some(&key), None, host.limit, NO_TAB, id) {
        Choice::Reuse(i) => {
            let process = procs[i].clone();
            if !process.add_tab(NO_TAB, id, entry) { return None; }
            process
        }
        // (Not the last place: another tab may need it before this one does,
        // and would have background tabs put away for it.)
        Choice::New if admission::choose(&slots, Some(&key), None, host.limit.saturating_sub(1), NO_TAB, id) == Choice::New => {
            place = Some(Place::take(&host.ahead)?);
            let process = spawn_process(&config, host.private, Some(key), true, NO_TAB, id, entry).ok()?;
            host.started(&process);
            procs.push(process.clone());
            process
        }
        _ => return None,
    };
    drop(procs);
    Some(Ahead { host, process, id, place })
}

/// How long an ended process keeps its place at most, when nothing says that it has gone.
#[cfg(not(target_os = "android"))]
const LEAVING: Duration = EXIT_GRACE.saturating_add(Duration::from_secs(1));
/// (Here the system ends it and says nothing: always this long.)
#[cfg(any(test, target_os = "android"))]
const LEAVING_UNSEEN: Duration = Duration::from_secs(1);

/// Keep `place` until the process has `gone`, `most` at the longest.
fn leave(place: Option<Place>, gone: impl Fn() -> bool, most: Duration) {
    let deadline = Instant::now() + most;
    while place.is_some() && !gone() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(10)); }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        if !self.host.finish_tab(&self.process, NO_TAB, self.id) { return; }
        // (It may take its time to end, and has its place until then.)
        let (process, place) = (self.process.clone(), self.place.take());
        let wait = move || {
            end(&process);
            #[cfg(not(target_os = "android"))]
            leave(place, || process.exited.load(Ordering::SeqCst), LEAVING);
            #[cfg(target_os = "android")]
            leave(place, || false, LEAVING_UNSEEN);
        };
        if !spawn_stream_thread("rabbithole-ahead-end".into(), wait) { close_now(&self.process); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that goes elsewhere all the time after one press.
    #[test]
    fn a_process_nobody_sees_end_keeps_its_place_a_while() {
        let places: Arc<AtomicUsize> = Arc::default();
        let mut started = Vec::new();
        for _ in 0..20 {
            let Some(place) = Place::take(&places) else { continue };
            started.push(std::thread::spawn(move || leave(Some(place), || false, LEAVING_UNSEEN)));
        }
        assert_eq!(started.len(), MOST, "started by 20 navigations at once");
        for t in started { t.join().unwrap(); }
        assert_eq!(places.load(Ordering::SeqCst), 0, "and gives it back");
        // One that is seen to end gives it back then.
        let start = Instant::now();
        leave(Place::take(&places), || true, Duration::from_secs(60));
        assert!(start.elapsed() < Duration::from_secs(30) && places.load(Ordering::SeqCst) == 0);
    }
}
