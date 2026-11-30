use super::*;

const FIRST: &str = "https://first.example";
const SECOND: &str = "https://second.example";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rh-cache-profile-{}-{stamp}-{id}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("cache.storage")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entry(key: &str, body: &[u8]) -> CacheEntry {
    CacheEntry { key: key.to_string(), url: format!("{FIRST}/{key}"), meta: format!("\"{key}\""), body: body.into() }
}

fn put(store: &CacheStorage, id: u64, origin: &str, entry: CacheEntry) {
    loop {
        let (revision, _) = store.query(id, origin, &entry.url, false, false).unwrap();
        if store.replace(id, origin, revision, &[], vec![entry.clone()]).unwrap() {
            return;
        }
    }
}

fn keys(store: &CacheStorage, id: u64, origin: &str) -> Vec<String> {
    store.query(id, origin, "", false, false).unwrap().1.into_iter().map(|row| row.key).collect()
}

#[test]
fn cache_storage_reopens_named_records_in_order_and_keeps_detached_records_in_session() {
    let scratch = Scratch::new();
    let path = scratch.path();
    let store = CacheStorage::open(&path).unwrap();
    assert_eq!(store.path(), Some(scratch.0.canonicalize().unwrap().join("cache.storage")));
    let a = store.open_cache(FIRST.into(), "first".into()).unwrap();
    let detached = store.open_cache(FIRST.into(), "detached".into()).unwrap();
    let b = store.open_cache(FIRST.into(), "last".into()).unwrap();
    let c = store.open_cache(SECOND.into(), "first".into()).unwrap();
    put(&store, a, FIRST, entry("one", &[0, 128, 255]));
    put(&store, a, FIRST, entry("two", b"two"));
    put(&store, a, FIRST, entry("one", &[0, 255, 128]));
    put(&store, detached, FIRST, entry("gone", b"session only"));
    put(&store, c, SECOND, entry("other", b"second origin"));
    assert!(store.delete_cache(FIRST, "detached").unwrap());
    assert_eq!(keys(&store, detached, FIRST), ["gone"]);
    assert_eq!(store.names(FIRST), ["first", "last"]);
    assert_eq!(keys(&store, a, FIRST), ["one", "two"]);
    assert!(store.query(c, FIRST, "", false, true).is_err());
    assert_ne!(a, b);
    drop(store);

    let reopened = CacheStorage::open(path).unwrap();
    assert_eq!(reopened.names(FIRST), ["first", "last"]);
    assert_eq!(reopened.names(SECOND), ["first"]);
    let first = reopened.find(FIRST, "first").unwrap();
    let (_, rows) = reopened.query(first, FIRST, "", false, true).unwrap();
    assert_eq!((rows[0].key.as_str(), rows[1].key.as_str()), ("one", "two"));
    assert_eq!(rows[0].body.as_deref(), Some(&[0, 255, 128][..]));
    assert_eq!(reopened.usage(&Url::parse_absolute(FIRST).unwrap()).caches, 3);
}

#[test]
fn cache_storage_shares_threads_and_rejects_stale_removals() {
    let scratch = Scratch::new();
    let path = scratch.path();
    let store = CacheStorage::open(&path).unwrap();
    let second_handle = CacheStorage::open(&path).unwrap();
    assert!(store.same_store(&second_handle));
    let id = store.open_cache(FIRST.into(), "shared".into()).unwrap();
    put(&store, id, FIRST, entry("stable", b"prior"));
    let (stale, rows) = store.query(id, FIRST, "", false, true).unwrap();
    let worker = std::thread::spawn(move || {
        put(&second_handle, id, FIRST, entry("stable", b"current"));
        for n in 0..8 {
            put(&second_handle, id, FIRST, entry(&format!("worker-{n}"), b"new"));
        }
    });
    for n in 0..8 {
        put(&store, id, FIRST, entry(&format!("main-{n}"), b"new"));
    }
    worker.join().unwrap();
    assert!(!store.replace(id, FIRST, stale, &["stable".into()], Vec::new()).unwrap());
    assert_eq!(rows[0].body.as_deref(), Some(&b"prior"[..]));
    drop(store);

    let reopened = CacheStorage::open(path).unwrap();
    let id = reopened.find(FIRST, "shared").unwrap();
    assert_eq!(keys(&reopened, id, FIRST).len(), 17);
    let (_, rows) = reopened.query(id, FIRST, &format!("{FIRST}/stable"), false, true).unwrap();
    assert_eq!(rows[0].body.as_deref(), Some(&b"current"[..]));
}

#[test]
fn cache_storage_clear_origin_preserves_other_origins_and_does_not_reuse_live_ids() {
    let scratch = Scratch::new();
    let store = CacheStorage::open(scratch.path()).unwrap();
    let one = store.open_cache(FIRST.into(), "name".into()).unwrap();
    let two = store.open_cache(SECOND.into(), "name".into()).unwrap();
    let origin = Url::parse_absolute(FIRST).unwrap();
    store.set_limits(CacheStorageLimits { max_total_bytes: 4096, max_origin_bytes: 4096, max_entries: 4, max_caches: 4 }).unwrap();
    assert!(store.quota(&origin) < 4096);
    store.clear_origin(&origin).unwrap();
    assert_eq!(store.origins(), [SECOND]);
    assert!(store.query(one, FIRST, "", false, false).is_err());
    assert!(store.query(two, SECOND, "", false, false).is_ok());
    assert_ne!(store.open_cache(FIRST.into(), "name".into()).unwrap(), one);
    store.clear().unwrap();
    assert!(store.origins().is_empty());
    drop(store);
    let reopened = CacheStorage::open(scratch.path()).unwrap();
    assert!(reopened.origins().is_empty());
    assert_eq!(reopened.quota(&origin), 4096);
    assert_eq!(CacheStorage::default().path(), None);
}

#[test]
fn cache_storage_write_failure_rolls_back_and_corruption_does_not_reset_data() {
    let scratch = Scratch::new();
    let path = scratch.path();
    let saved = scratch.0.join("valid.storage");
    let store = CacheStorage::open(&path).unwrap();
    let id = store.open_cache(FIRST.into(), "saved".into()).unwrap();
    let (revision, _) = store.query(id, FIRST, "", false, false).unwrap();
    fs::rename(&path, &saved).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(matches!(store.replace(id, FIRST, revision, &[], vec![entry("late", b"fail")]), Err(WriteError::Storage(_))));
    assert!(keys(&store, id, FIRST).is_empty());
    fs::remove_dir(&path).unwrap();
    fs::rename(saved, &path).unwrap();
    drop(store);
    let mut broken = fs::read(&path).unwrap();
    *broken.last_mut().unwrap() ^= 1;
    fs::write(&path, &broken).unwrap();
    assert_eq!(CacheStorage::open(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(fs::read(path).unwrap(), broken);
}

#[test]
fn cache_storage_is_shared_by_hosts_with_distinct_service_worker_registries() {
    use crate::tests::{run, MockEnv};
    use crate::{ScriptHost, ServiceWorkerRegistry};

    let scratch = Scratch::new();
    let profile = CacheStorage::open(scratch.path()).unwrap();
    let registry_a = ServiceWorkerRegistry::default();
    let registry_b = ServiceWorkerRegistry::default();
    registry_a.configure_cache_storage(profile.clone()).unwrap();
    registry_b.configure_cache_storage(profile.clone()).unwrap();
    let mut first = MockEnv::new("<body></body>");
    first.service_worker_registry = Some(registry_a.clone());
    let mut first_host = ScriptHost::new(&mut first);
    let mut second = MockEnv::new("<body></body>");
    second.service_worker_registry = Some(registry_b);
    let mut second_host = ScriptHost::new(&mut second);
    assert!(registry_a.configure_cache_storage(CacheStorage::default()).is_err());
    first.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), String::new()));
    run(&mut first, &mut first_host, "navigator.serviceWorker.register('sw.js');");
    for turn in 0..15 {
        first.now = 1010.0 + f64::from(turn) * 10.0;
        let now = first.now;
        first_host.run_timers(&mut first, now);
        first_host.run_jobs(&mut first);
    }
    let registrations = "navigator.serviceWorker.getRegistrations().then(r=>console.log(r.length));";
    assert_eq!(run(&mut first, &mut first_host, registrations), ["1"]);
    assert_eq!(run(&mut second, &mut second_host, registrations), ["0"]);
    assert_eq!(run(&mut first, &mut first_host, "caches.open('assets').then(c=>c.put('key',new Response(new Uint8Array([0,255]),{status:203}))).then(()=>console.log('stored'));"), ["stored"]);
    assert_eq!(run(&mut second, &mut second_host, "caches.match('key').then(async r=>console.log(r.status,Array.from(new Uint8Array(await r.arrayBuffer())).join(',')));"), ["203 0,255"]);
    assert_eq!(run(&mut first, &mut first_host, "var old; caches.open('assets').then(c=>{old=c;return caches.delete('assets')}).then(console.log);"), ["true"]);
    assert_eq!(run(&mut second, &mut second_host, "caches.has('assets').then(console.log);"), ["false"]);
    assert_eq!(run(&mut first, &mut first_host, "old.match('key').then(r=>console.log(r.status));"), ["203"]);
}
