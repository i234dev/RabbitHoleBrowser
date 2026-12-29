//! Profile decisions are keyed by the exact HTTPS origin and the network
//! permission. Reads see revocations made in another browser window.

use super::{AddressSpace, Url};
use crate::profile::Profile;
use rabbithole_engine::net::storage_io::atomic_write;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// After so many "Not now" the questions of an origin stop for the session.
const PATIENCE: u32 = 3;
const LIMIT: u64 = 512 * 1024;
type Rules = BTreeMap<(String, AddressSpace), bool>;

pub(super) fn origin_url(origin: &str) -> Option<Url> {
    if origin.len() > 1024 || !origin.is_ascii() || origin.bytes().any(|b| b <= b' ' || b == 127) {
        return None;
    }
    Url::parse_absolute(origin).filter(|url| url.scheme == "https" && !url.host.is_empty() && url.origin() == origin)
}

fn space(name: &str) -> Option<AddressSpace> {
    [AddressSpace::Local, AddressSpace::Loopback].into_iter().find(|s| s.feature() == name)
}

fn parse(text: &str) -> Rules {
    text.lines().filter_map(|line| {
        let (origin, rest) = line.split_once('\t')?;
        let (name, value) = rest.split_once('\t')?;
        let allow = match value { "allow" => true, "block" => false, _ => return None };
        origin_url(origin)?;
        Some(((origin.to_owned(), space(name)?), allow))
    }).collect()
}

fn read(path: &Path) -> io::Result<String> {
    let file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        other => other?,
    };
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT { return Err(io::Error::other("network permissions file too large")); }
    Ok(text)
}

struct Held<'a>(&'a File);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Default)]
struct State {
    snapshot: String,
    rules: Rules,
    /// Never fall back to a stale disk grant after a failed revocation.
    unavailable: bool,
}

impl State {
    fn refresh(&mut self, path: &Path) -> io::Result<()> {
        let text = read(path)?;
        if text != self.snapshot {
            self.rules = parse(&text);
            self.snapshot = text;
        }
        Ok(())
    }
}

pub(in crate::gui) struct Decisions {
    path: Option<PathBuf>,
    state: Mutex<State>,
    /// How often each origin was put off in this session, and for what. Never
    /// on disk: it is no decision.
    put_off: Mutex<BTreeMap<String, (u32, BTreeSet<AddressSpace>)>>,
}

impl Decisions {
    pub(in crate::gui) fn new(profile: &Profile, private: bool) -> Self {
        Self { path: (!private).then(|| profile.dir.join("local-network.txt")), state: Mutex::default(), put_off: Mutex::default() }
    }

    fn inspect<T>(&self, visit: impl FnOnce(&Rules) -> T) -> io::Result<T> {
        let mut state = self.state.lock().map_err(|_| io::Error::other("network permissions unavailable"))?;
        if state.unavailable { return Err(io::Error::other("network permissions could not be saved")); }
        if let Some(path) = &self.path { state.refresh(path)?; }
        Ok(visit(&state.rules))
    }

    pub(super) fn get(&self, origin: &str, target: AddressSpace) -> Option<bool> {
        self.inspect(|rules| rules.get(&(origin.to_owned(), target)).copied()).unwrap_or(Some(false))
    }

    /// The user said "Not now".
    pub(super) fn put_off(&self, origin: &str, target: AddressSpace) {
        let mut all = self.put_off.lock().unwrap_or_else(|e| e.into_inner());
        let (times, spaces) = all.entry(origin.to_owned()).or_default();
        *times = times.saturating_add(1);
        spaces.insert(target);
    }

    /// Was `origin` put off so often that it does not ask any more?
    pub(super) fn is_silent(&self, origin: &str) -> bool {
        self.put_off.lock().unwrap_or_else(|e| e.into_inner()).get(origin).is_some_and(|(times, _)| *times >= PATIENCE)
    }

    /// What silent origins asked for and has no decision, for the settings.
    pub(in crate::gui) fn silent(&self) -> Vec<(String, AddressSpace)> {
        let all = self.put_off.lock().unwrap_or_else(|e| e.into_inner()).clone();
        all.into_iter().filter(|(_, (times, _))| *times >= PATIENCE)
            .flat_map(|(origin, (_, spaces))| spaces.into_iter().map(move |space| (origin.clone(), space)))
            .filter(|(origin, space)| self.get(origin, *space).is_none()).collect()
    }

    fn forget_put_off(&self, gone: impl Fn(&str) -> bool) {
        self.put_off.lock().unwrap_or_else(|e| e.into_inner()).retain(|origin, _| !gone(origin));
    }

    pub(in crate::gui) fn list(&self) -> Vec<(String, AddressSpace, bool)> {
        self.inspect(|rules| rules.iter().map(|((origin, target), granted)| (origin.clone(), *target, *granted)).collect())
            .unwrap_or_default()
    }

    /// The UI writes only on an explicit choice, reset, or site-data clear.
    /// No lock is held while a network thread waits for that choice.
    fn edit(&self, change: impl FnOnce(&mut Rules)) -> io::Result<()> {
        let mut state = self.state.lock().map_err(|_| io::Error::other("network permissions unavailable"))?;
        let Some(path) = &self.path else {
            change(&mut state.rules);
            return Ok(());
        };
        state.unavailable = true;
        // A separate file keeps the lock in place across atomic replacement.
        let guard = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path.with_extension("lock"))?;
        guard.try_lock().map_err(|_| io::Error::other("network permissions busy in another window"))?;
        // Let go by hand: closing the file is not enough while a process that
        // starts just now still has a copy of it.
        let _held = Held(&guard);
        let mut rules = parse(&read(path)?);
        change(&mut rules);
        let mut text = String::new();
        for ((origin, target), grant) in &rules {
            let action = if *grant { "allow" } else { "block" };
            text.push_str(&format!("{origin}\t{}\t{action}\n", target.feature()));
        }
        if text.len() as u64 > LIMIT { return Err(io::Error::other("network permissions full")); }
        atomic_write(path, |file| file.write_all(text.as_bytes()))?;
        state.snapshot = text;
        state.rules = rules;
        state.unavailable = false;
        Ok(())
    }

    pub(super) fn remember(&self, origin: &str, target: AddressSpace, allow: bool) -> io::Result<()> {
        if origin_url(origin).is_none() || target == AddressSpace::Public {
            return Err(io::Error::other("invalid local network permission"));
        }
        self.edit(|rules| { rules.insert((origin.to_owned(), target), allow); })
    }

    /// The user allows it in the settings, without a question.
    pub(in crate::gui) fn allow(&self, origin: &str, feature: &str) -> io::Result<()> {
        self.remember(origin, space(feature).unwrap_or(AddressSpace::Public), true)
    }

    pub(in crate::gui) fn reset(&self, origin: &str, feature: &str) -> io::Result<()> {
        let target = space(feature).filter(|_| origin_url(origin).is_some())
            .ok_or_else(|| io::Error::other("invalid local network permission"))?;
        self.forget_put_off(|known| known == origin);
        self.edit(|rules| { rules.remove(&(origin.to_owned(), target)); })
    }

    pub(in crate::gui) fn clear(&self, host: Option<&str>) -> io::Result<()> {
        self.forget_put_off(|origin| host.is_none_or(|host| origin_url(origin).is_none_or(|url| url.host == host)));
        self.edit(|rules| match host {
            Some(host) => rules.retain(|(origin, _), _| origin_url(origin).is_some_and(|url| url.host != host)),
            None => rules.clear(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AddressSpace::{Local, Loopback};

    #[test]
    fn only_a_canonical_https_origin_and_a_known_choice_are_read() {
        let text = "http://a.test\tlocal-network\tallow\nhttps://a.test/path\tlocal-network\tallow\n\
            https://user@a.test\tlocal-network\tallow\nhttps://a.test\tunknown\tallow\n\
            https://b.test\tlocal-network\tonce\nhttps://a.test:8443\tloopback-network\tblock\n";
        assert_eq!(parse(text), BTreeMap::from([(("https://a.test:8443".into(), Loopback), false)]));
    }

    #[test]
    fn private_and_regular_decisions_do_not_mix_and_reset_survives_reopen() {
        let path = std::env::temp_dir().join(format!("rh-local-permissions-{}", std::process::id()));
        let profile = Profile::at(&path);
        let a = "https://a.test";
        let port = "https://a.test:8443";
        let b = "https://b.test";
        let regular = Decisions::new(&profile, false);
        regular.clear(None).unwrap();
        regular.remember(a, Local, true).unwrap();
        regular.remember(a, Loopback, false).unwrap();
        regular.remember(port, Local, true).unwrap();
        let private = Decisions::new(&profile, true);
        assert!(private.list().is_empty());
        private.remember(a, Local, false).unwrap();
        assert_eq!(private.get(a, Local), Some(false));
        drop(private);
        assert!(Decisions::new(&profile, true).list().is_empty());
        let other = Decisions::new(&profile, false);
        assert_eq!(other.get(a, Local), Some(true));
        other.reset(a, "local-network").unwrap();
        assert_eq!(regular.get(a, Local), None);
        assert_eq!(regular.get(a, Loopback), Some(false));
        assert_eq!(regular.get(port, Local), Some(true));
        regular.remember(b, Loopback, true).unwrap();
        regular.clear(Some("a.test")).unwrap();
        assert_eq!(other.list(), vec![(b.into(), Loopback, true)]);
        other.clear(None).unwrap();
        assert!(regular.list().is_empty());
        std::fs::remove_dir_all(path).unwrap();
    }
}
