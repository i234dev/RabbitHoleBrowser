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

pub(crate) struct Ahead {
    host: Arc<Host>,
    process: Arc<Process>,
    id: u64,
}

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
    let process = match admission::choose(&slots, Some(&key), None, host.limit, NO_TAB, id) {
        Choice::Reuse(i) => {
            let process = procs[i].clone();
            if !process.add_tab(NO_TAB, id, entry) { return None; }
            process
        }
        // (Not the last place: another tab may need it before this one does,
        // and would have background tabs put away for it.)
        Choice::New if admission::choose(&slots, Some(&key), None, host.limit.saturating_sub(1), NO_TAB, id) == Choice::New => {
            let process = spawn_process(&config, Some(key), true, NO_TAB, id, entry).ok()?;
            host.started(&process);
            procs.push(process.clone());
            process
        }
        _ => return None,
    };
    drop(procs);
    Some(Ahead { host, process, id })
}

impl Drop for Ahead {
    fn drop(&mut self) {
        if !self.host.finish_tab(&self.process, NO_TAB, self.id) { return; }
        // (It may take its time to end.)
        let process = self.process.clone();
        if !spawn_stream_thread("rabbithole-ahead-end".into(), move || end(&process)) { close_now(&self.process); }
    }
}
