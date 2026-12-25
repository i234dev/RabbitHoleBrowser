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
    assert_eq!(store.names(FIRST).unwrap(), ["first", "last"]);
    assert_eq!(keys(&store, a, FIRST), ["one", "two"]);
    assert!(store.query(c, FIRST, "", false, true).is_err());
    assert_ne!(a, b);
    drop(store);

    let reopened = CacheStorage::open(path).unwrap();
    assert_eq!(reopened.names(FIRST).unwrap(), ["first", "last"]);
    assert_eq!(reopened.names(SECOND).unwrap(), ["first"]);
    let first = reopened.find(FIRST, "first").unwrap().unwrap();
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
    let id = reopened.find(FIRST, "shared").unwrap().unwrap();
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
    assert!(matches!(renderer(&store).replace(id, FIRST, revision, &[], vec![broker_entry()]), Err(WriteError::Storage(_))));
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

struct Browser(CacheStorage);

impl CacheBroker for Browser {
    fn call(&self, origin: &str, call: CacheCall) -> CacheReply {
        self.0.serve(origin, call)
    }
}

fn renderer(profile: &CacheStorage) -> CacheStorage {
    CacheStorage::with_broker(Arc::new(Browser(profile.clone())))
}

fn broker_entry() -> CacheEntry {
    let url = "https://cdn.example/asset?v=2".to_string();
    let key = format!(r#"{{"url":"{url}","headers":[["accept","text/plain"]]}}"#);
    let response = r#"{"status":203,"statusText":"Stored","headers":[["vary","Accept"]],"url":"","type":"default","redirected":false}"#;
    let meta = format!(r#"{{"request":{key},"response":{response}}}"#);
    CacheEntry { key, url, meta, body: Arc::from([0, 128, 255]) }
}

#[test]
fn cache_storage_broker_shares_revisions_and_reopens_the_profile() {
    let scratch = Scratch::new();
    let profile = CacheStorage::open(scratch.path()).unwrap();
    let a = renderer(&profile);
    let b = renderer(&profile);
    let id = a.open_cache(FIRST.into(), "assets".into()).unwrap();
    let entry = broker_entry();
    assert!(a.replace(id, FIRST, 0, &[], vec![entry.clone()]).unwrap());
    assert_eq!(b.find(FIRST, "assets").unwrap(), Some(id));
    let (revision, rows) = b.query(id, FIRST, "https://cdn.example/asset?v=1", true, false).unwrap();
    assert_eq!(rows, [CacheRow { key: entry.key.clone(), meta: entry.meta.clone(), body: None }]);
    assert!(b.query(id, FIRST, "https://cdn.example/asset?v=1", false, true).unwrap().1.is_empty());
    assert!(!b.replace(id, FIRST, 0, &[entry.key.clone()], Vec::new()).unwrap());
    assert_eq!(a.query(id, FIRST, "", false, true).unwrap().0, revision);
    let url = Url::parse_absolute(FIRST).unwrap();
    assert_eq!(a.usage(&url).origin_bytes, profile.usage(&url).origin_bytes);
    assert_eq!(a.quota(&url), profile.quota(&url));
    assert_eq!(a.path(), None);
    assert!(a.origins().is_empty());
    assert!(a.clear_origin(&url).is_err());
    assert!(a.clear().is_err());
    assert!(a.set_limits(CacheStorageLimits::default()).is_err());
    assert_eq!(a.serve(FIRST, CacheCall::Names), CacheReply::Denied);
    drop((a, b, profile));

    let reopened = CacheStorage::open(scratch.path()).unwrap();
    let c = renderer(&reopened);
    let id = c.find(FIRST, "assets").unwrap().unwrap();
    assert!(c.delete_cache(FIRST, "assets").unwrap());
    assert!(c.names(FIRST).unwrap().is_empty());
    assert_ne!(c.open_cache(FIRST.into(), "assets".into()).unwrap(), id);
    let (_, rows) = c.query(id, FIRST, &entry.url, false, true).unwrap();
    assert_eq!(rows, [CacheRow { key: entry.key, meta: entry.meta, body: Some(entry.body) }]);
}

#[test]
fn cache_storage_broker_rejects_bad_batches_without_changing_the_snapshot() {
    let scratch = Scratch::new();
    let profile = CacheStorage::open(scratch.path()).unwrap();
    for origin in ["null", "http://insecure.example", "https://first.example/path", "https://first.example:443", "https://user@first.example"] {
        assert_eq!(profile.serve(origin, CacheCall::Open("test".into())), CacheReply::Denied, "{origin}");
    }
    assert!(profile.origins().is_empty());
    profile.set_limits(CacheStorageLimits { max_total_bytes: 4096, max_origin_bytes: 2048, max_entries: 4, max_caches: 2 }).unwrap();
    let a = renderer(&profile);
    let id = a.open_cache(FIRST.into(), "assets".into()).unwrap();
    let good = broker_entry();
    assert!(a.replace(id, FIRST, 0, &[], vec![good.clone()]).unwrap());
    let saved = fs::read(scratch.path()).unwrap();
    assert!(a.find(SECOND, "assets").unwrap().is_none());
    assert!(a.query(id, SECOND, "", false, true).is_err());
    assert!(a.replace(id, SECOND, 1, &[good.key.clone()], Vec::new()).is_err());
    let commit = |puts| profile.serve(FIRST, CacheCall::Replace { id, revision: 1, removals: vec![good.key.clone()], puts });
    assert_eq!(commit(vec![good.clone(), good.clone()]), CacheReply::Denied);
    for bad in [
        CacheEntry { key: "unrelated".into(), ..good.clone() },
        CacheEntry { url: "file:///local".into(), ..good.clone() },
        CacheEntry { meta: "{}".into(), ..good.clone() },
        CacheEntry { meta: good.meta.replace("203", "206"), ..good.clone() },
        CacheEntry { meta: good.meta.replace("Accept", "*"), ..good.clone() },
        CacheEntry { meta: good.meta.replace("Stored", r"bad\r\nvalue"), ..good.clone() },
    ] {
        assert_eq!(commit(vec![bad]), CacheReply::Denied);
    }
    assert_eq!(commit(vec![CacheEntry { meta: "x".repeat(1024 * 1024 + 1), ..good.clone() }]), CacheReply::Quota);
    let huge = CacheEntry { body: vec![0; 4096].into(), ..good.clone() };
    assert!(matches!(a.replace(id, FIRST, 1, &[], vec![huge]), Err(WriteError::Quota)));
    assert_eq!(a.query(id, FIRST, "", false, false).unwrap().0, 1);
    assert_eq!(fs::read(scratch.path()).unwrap(), saved);
}

#[test]
fn cache_storage_broker_accepts_the_js_cache_encoding_after_a_renderer_change() {
    use crate::tests::{run, MockEnv};
    use crate::{ScriptHost, ServiceWorkerRegistry};

    let profile = CacheStorage::default();
    let execute = |script: &str| {
        let registry = ServiceWorkerRegistry::default();
        registry.configure_cache_storage(renderer(&profile)).unwrap();
        let mut env = MockEnv::new("<body></body>");
        env.service_worker_registry = Some(registry);
        let mut host = ScriptHost::new(&mut env);
        run(&mut env, &mut host, script)
    };
    assert_eq!(execute(r#"
        caches.open('assets').then(c=>c.put('key#fragment',
            new Response(new Uint8Array([0,255]), {status:203, headers:{'x-cache':'stored'}})))
          .then(()=>console.log('stored'));
    "#), ["stored"]);
    assert_eq!(execute(r#"
        caches.match('key').then(async r=>console.log(r.status,r.headers.get('x-cache'),
            Array.from(new Uint8Array(await r.arrayBuffer())).join(',')));
    "#), ["203 stored 0,255"]);
}

/// An entry of FIRST with real metadata: `(status, type, response URL, headers)`.
fn saved(key: &str, (status, kind, url, headers): (u16, &str, &str, &str), body: &[u8]) -> CacheEntry {
    CacheEntry {
        meta: format!(r#"{{"request":{{"url":"{FIRST}/{key}","headers":[]}},"response":{{"status":{status},"statusText":"","headers":[{headers}],"url":"{url}","type":"{kind}","redirected":false}}}}"#),
        ..entry(key, body)
    }
}

const TEXT: &str = r#"["content-type","text/plain"]"#;
const LOST: (u16, &str, &str, &str) = (200, "cors", SECOND, TEXT);

fn marker(path: &Path) -> PathBuf {
    path.with_file_name("cache.storage.bodies-checked")
}

/// A file as the earlier version leaves it: no marker beside it.
fn spoiled(path: &Path) {
    let store = CacheStorage::open(path).unwrap();
    let id = store.open_cache(FIRST.into(), "saved".into()).unwrap();
    for entry in [
        saved("lost", LOST, b""),
        saved("lost-too", (404, "basic", FIRST, r#"["content-length","12"]"#), b""),
        saved("whole", LOST, b"bytes"),
        saved("empty", (200, "basic", FIRST, r#"["content-length","0"]"#), b""),
        saved("no-content", (204, "basic", FIRST, TEXT), b""),
        saved("opaque", (0, "opaque", "", ""), b""),
        saved("made-by-the-page", (200, "default", "", TEXT), b""),
    ] { put(&store, id, FIRST, entry); }
    drop(store);
    fs::remove_file(marker(path)).unwrap();
}

const STAY: [&str; 5] = ["whole", "empty", "no-content", "opaque", "made-by-the-page"];

fn saved_keys(store: &CacheStorage) -> Vec<String> {
    keys(store, store.find(FIRST, "saved").unwrap().unwrap(), FIRST)
}

#[test]
fn cache_storage_forgets_once_what_was_saved_without_its_body() {
    let scratch = Scratch::new();
    let path = scratch.path();
    spoiled(&path);
    let before = fs::read(&path).unwrap();

    // Until a snapshot is saved, every start repeats the pass.
    for _ in 0..2 {
        assert_eq!(saved_keys(&CacheStorage::open(&path).unwrap()), STAY);
        assert_eq!(fs::read(&path).unwrap(), before, "a start does not rewrite the file");
        assert!(!marker(&path).exists());
    }
    let store = CacheStorage::open(&path).unwrap();
    let id = store.find(FIRST, "saved").unwrap().unwrap();
    // This one really is empty and says nothing about it.
    put(&store, id, FIRST, saved("later", LOST, b""));
    assert!(marker(&path).exists());
    drop(store);

    let after = fs::read(&path).unwrap();
    let again = CacheStorage::open(&path).unwrap();
    assert_eq!(saved_keys(&again), [&STAY[..], &["later"]].concat(), "the second start touches nothing");
    assert_eq!(fs::read(&path).unwrap(), after);
    // The format is the one earlier versions read.
    assert_eq!(&after[..8], b"RHCACH01");
}

#[test]
fn cache_storage_marks_a_new_or_sound_file_at_once() {
    let scratch = Scratch::new();
    let path = scratch.path();
    drop(CacheStorage::open(&path).unwrap());
    assert!(marker(&path).exists() && !path.exists());
    let store = CacheStorage::open(&path).unwrap();
    let id = store.open_cache(FIRST.into(), "saved".into()).unwrap();
    put(&store, id, FIRST, saved("whole", LOST, b"bytes"));
    drop(store);
    fs::remove_file(marker(&path)).unwrap();
    let before = fs::read(&path).unwrap();
    drop(CacheStorage::open(&path).unwrap());
    assert!(marker(&path).exists());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn cache_storage_starts_when_the_pass_cannot_be_saved() {
    let scratch = Scratch::new();
    let path = scratch.path();
    spoiled(&path);
    fs::create_dir(scratch.0.join("moved")).unwrap();
    let store = CacheStorage::open(&path).unwrap();
    let id = store.find(FIRST, "saved").unwrap().unwrap();
    let good = scratch.0.join("moved/cache.storage");
    fs::rename(&path, &good).unwrap();
    fs::create_dir(&path).unwrap();
    let (revision, _) = store.query(id, FIRST, "", false, false).unwrap();
    assert!(store.replace(id, FIRST, revision, &[], vec![saved("late", LOST, b"x")]).is_err());
    assert!(!marker(&path).exists(), "a failed save leaves no marker");
    assert_eq!(saved_keys(&store), STAY);
    fs::remove_dir(&path).unwrap();
    fs::rename(&good, &path).unwrap();
    put(&store, id, FIRST, saved("late", LOST, b"x"));
    assert!(marker(&path).exists());
}

/// The cost of the pass at a start; run by hand with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn cache_storage_pass_cost() {
    let scratch = Scratch::new();
    let path = scratch.path();
    let store = CacheStorage::open(&path).unwrap();
    let id = store.open_cache(FIRST.into(), "saved".into()).unwrap();
    let (revision, _) = store.query(id, FIRST, "", false, false).unwrap();
    let body = vec![b'x'; 900];
    let entries = (0..12_000).map(|n| saved(&format!("k{n}"), LOST, if n % 4 == 0 { b"" } else { &body })).collect();
    assert!(store.replace(id, FIRST, revision, &[], entries).unwrap());
    drop(store);
    for forget in [false, true, false, true, false, true] {
        let start = std::time::Instant::now();
        let (_, forgotten) = disk::read(&path, forget).unwrap();
        println!("forget {forget}: {:?}, {forgotten} left out, {} bytes", start.elapsed(), fs::metadata(&path).unwrap().len());
    }
}
