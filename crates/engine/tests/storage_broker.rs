//! A renderer-side engine persisting through a `StorageBroker`, with no paths.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::script::IndexedDbRegistry;
use rabbithole_engine::{Engine, FileStorageBroker, LocalStorage, Page, StorageBroker, Viewport};

const VIEWPORT: Viewport = Viewport { width: 640.0, height: 480.0 };
const A: &str = "http://a.example.test/";
const B: &str = "http://b.example.test/";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!("rh-broker-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&path).unwrap();
        Scratch(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine
}

fn brokered(broker: &Arc<dyn StorageBroker>) -> Engine {
    let mut engine = engine();
    engine.set_storage_broker(broker.clone());
    engine
}

fn page(engine: &mut Engine, url: &str) -> Page {
    engine.load_html("<!doctype html><body>broker test", Url::parse(url).unwrap(), VIEWPORT)
}

fn wait(engine: &Engine, page: &mut Page, condition: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        if engine.eval_in_page(page, condition) == "true" { return; }
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("condition did not settle: {condition}; console={:?}", page.take_console());
}

fn file_broker(dir: &Path) -> Arc<FileStorageBroker> {
    Arc::new(FileStorageBroker::open(dir.join("localstorage.txt"), dir.join("indexed-db")).unwrap())
}

/// Create a database, a store and two records.
const IDB_WRITE: &str = r#"
  var finished = false;
  const init = indexedDB.open('notes', 3);
  init.onupgradeneeded = () => {
    const store = init.result.createObjectStore('records', {keyPath: 'id', autoIncrement: true});
    store.add({name: 'one'});
    store.add({name: 'two'});
  };
  init.onsuccess = () => { init.result.close(); finished = true; };
"#;

fn idb_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "idb"))
        .map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap()))
        .collect()
}

#[test]
fn local_storage_is_shared_through_the_broker_persists_and_separates_origins() {
    let scratch = Scratch::new();
    let file = file_broker(&scratch.0);
    let broker: Arc<dyn StorageBroker> = file.clone();
    {
        let mut first = brokered(&broker);
        let mut page_a = page(&mut first, A);
        first.eval_in_page(&mut page_a, "localStorage.setItem('k', 'v1'); localStorage.setItem('gone', 'x'); localStorage.removeItem('gone')");
        let mut page_b = page(&mut first, B);
        first.eval_in_page(&mut page_b, "localStorage.setItem('k', 'other')");

        // A second engine through the same broker sees the data per origin.
        let mut second = brokered(&broker);
        let mut seen_a = page(&mut second, A);
        assert_eq!(second.eval_in_page(&mut seen_a, "localStorage.getItem('k') + '|' + localStorage.length"), "'v1|1'");
        let mut seen_b = page(&mut second, B);
        assert_eq!(second.eval_in_page(&mut seen_b, "localStorage.getItem('k')"), "'other'");
        // Writes from the second engine reach the broker too.
        second.eval_in_page(&mut seen_a, "localStorage.setItem('second', '2')");
    }
    file.flush().unwrap();
    drop(broker);
    drop(file);

    let reopened = file_broker(&scratch.0);
    let mut area = reopened.local_load("http://a.example.test");
    area.sort();
    assert_eq!(area, [("k".to_string(), "v1".to_string()), ("second".to_string(), "2".to_string())]);
    assert_eq!(reopened.local_load("http://b.example.test"), [("k".to_string(), "other".to_string())]);
    assert!(reopened.local_load("http://c.example.test").is_empty());

    // A fresh renderer-side engine reads it back with clear() persisting as well.
    let broker: Arc<dyn StorageBroker> = reopened.clone();
    let mut third = brokered(&broker);
    let mut again = page(&mut third, A);
    assert_eq!(third.eval_in_page(&mut again, "localStorage.getItem('k')"), "'v1'");
    third.eval_in_page(&mut again, "localStorage.clear()");
    drop(third);
    assert!(reopened.local_load("http://a.example.test").is_empty());
    assert_eq!(reopened.local_load("http://b.example.test").len(), 1);
}

#[test]
fn local_storage_quota_still_applies_with_a_broker() {
    let scratch = Scratch::new();
    let broker: Arc<dyn StorageBroker> = file_broker(&scratch.0);
    let mut engine = brokered(&broker);
    let mut page = page(&mut engine, A);
    let outcome = engine.eval_in_page(&mut page, "try { localStorage.setItem('big', 'x'.repeat(6 * 1024 * 1024)); 'stored' } catch (e) { e.name }");
    assert_eq!(outcome, "'QuotaExceededError'");
    assert!(broker.local_load("http://a.example.test").is_empty());
    engine.eval_in_page(&mut page, "localStorage.setItem('small', 'x'.repeat(1000))");
    assert_eq!(broker.local_load("http://a.example.test").len(), 1);
}

#[test]
fn indexed_db_bytes_match_the_non_broker_path_and_survive_a_fresh_broker() {
    let direct = Scratch::new();
    let brokered_dir = Scratch::new();
    {
        let mut engine = engine();
        engine.set_indexed_db_storage_path(direct.0.join("indexed-db")).unwrap();
        let mut page = page(&mut engine, A);
        engine.eval_in_page(&mut page, IDB_WRITE);
        wait(&engine, &mut page, "finished === true");
    }
    {
        let file = file_broker(&brokered_dir.0);
        let broker: Arc<dyn StorageBroker> = file;
        let mut engine = brokered(&broker);
        let mut page = page(&mut engine, A);
        engine.eval_in_page(&mut page, IDB_WRITE);
        wait(&engine, &mut page, "finished === true");
        assert!(engine.indexed_db.usage("http://a.example.test") > 0);
    }
    let expected = idb_files(&direct.0.join("indexed-db"));
    assert_eq!(expected.len(), 1);
    assert_eq!(idb_files(&brokered_dir.0.join("indexed-db")), expected);

    // A fresh broker over the same directory serves the data to a new renderer;
    // another origin sees nothing.
    let broker: Arc<dyn StorageBroker> = file_broker(&brokered_dir.0);
    let mut engine = brokered(&broker);
    let mut page_a = page(&mut engine, A);
    engine.eval_in_page(&mut page_a, r#"
      var count = -1, version = -1;
      const request = indexedDB.open('notes');
      request.onsuccess = () => {
        const db = request.result; version = db.version;
        const get = db.transaction('records').objectStore('records').count();
        get.onsuccess = () => { count = get.result; db.close(); };
      };
    "#);
    wait(&engine, &mut page_a, "count === 2 && version === 3");
    let mut page_b = page(&mut engine, B);
    engine.eval_in_page(&mut page_b, "var dbs = -1; indexedDB.databases().then(list => dbs = list.length)");
    wait(&engine, &mut page_b, "dbs === 0");

    // Deleting the database goes through the broker and is durable.
    engine.eval_in_page(&mut page_a, "var deleted = false; indexedDB.deleteDatabase('notes').onsuccess = () => deleted = true");
    wait(&engine, &mut page_a, "deleted === true");
    drop((page_a, page_b));
    drop(engine);
    drop(broker);
    let reopened = file_broker(&brokered_dir.0);
    assert!(reopened.idb_load("http://a.example.test").is_empty());
}

#[test]
fn file_broker_rejects_snapshots_for_another_origin_or_garbage() {
    let scratch = Scratch::new();
    let broker = file_broker(&scratch.0);
    assert!(broker.idb_save("http://a.example.test", "notes", b"not a snapshot".to_vec()).is_err());
    assert!(broker.idb_load("http://a.example.test").is_empty());
}

/// A broker with no files at all: proves the renderer side needs none.
#[derive(Default)]
struct MemoryBroker {
    local: Mutex<BTreeMap<(String, String), String>>,
    idb: Mutex<BTreeMap<(String, String), Vec<u8>>>,
    calls: Mutex<Vec<String>>,
}
impl StorageBroker for MemoryBroker {
    fn local_load(&self, origin: &str) -> Vec<(String, String)> {
        self.calls.lock().unwrap().push(format!("local_load {origin}"));
        self.local.lock().unwrap().iter().filter(|((o, _), _)| o == origin).map(|((_, k), v)| (k.clone(), v.clone())).collect()
    }
    fn local_set(&self, origin: &str, key: &str, value: Option<&str>) {
        let mut local = self.local.lock().unwrap();
        match value {
            Some(value) => { local.insert((origin.into(), key.into()), value.into()); }
            None => { local.remove(&(origin.to_string(), key.to_string())); }
        }
    }
    fn local_clear(&self, origin: &str) { self.local.lock().unwrap().retain(|(o, _), _| o != origin); }
    fn idb_load(&self, origin: &str) -> Vec<(String, Vec<u8>)> {
        self.calls.lock().unwrap().push(format!("idb_load {origin}"));
        self.idb.lock().unwrap().iter().filter(|((o, _), _)| o == origin).map(|((_, n), b)| (n.clone(), b.clone())).collect()
    }
    fn idb_save(&self, origin: &str, name: &str, snapshot: Vec<u8>) -> std::io::Result<()> {
        self.calls.lock().unwrap().push(format!("idb_save {origin}"));
        self.idb.lock().unwrap().insert((origin.into(), name.into()), snapshot);
        Ok(())
    }
    fn idb_delete(&self, origin: &str, name: &str) -> std::io::Result<()> {
        self.idb.lock().unwrap().remove(&(origin.to_string(), name.to_string()));
        Ok(())
    }
}

#[test]
fn renderer_side_needs_no_files_and_loads_each_origin_once() {
    let memory = Arc::new(MemoryBroker::default());
    let broker: Arc<dyn StorageBroker> = memory.clone();
    let mut engine = brokered(&broker);
    let mut page = page(&mut engine, A);
    engine.eval_in_page(&mut page, "localStorage.setItem('a', '1'); localStorage.getItem('a'); localStorage.getItem('b')");
    engine.eval_in_page(&mut page, IDB_WRITE);
    wait(&engine, &mut page, "finished === true");
    assert_eq!(memory.local.lock().unwrap().len(), 1);
    let snapshots = memory.idb.lock().unwrap();
    assert_eq!(snapshots.len(), 1);
    assert!(snapshots.values().next().unwrap().starts_with(b"RHIDB\0\x01"));
    let calls = memory.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|call| call.starts_with("local_load")).count(), 1);
    assert_eq!(calls.iter().filter(|call| call.starts_with("idb_load")).count(), 1);
}

#[test]
fn indexed_db_only_persists_transactions_that_write_and_preserves_untouched_stores() {
    let memory = Arc::new(MemoryBroker::default());
    let broker: Arc<dyn StorageBroker> = memory.clone();
    {
        let mut engine = brokered(&broker);
        let mut page = page(&mut engine, A);
        engine.eval_in_page(&mut page, r#"
          var done = false;
          const open = indexedDB.open('partial', 1);
          open.onupgradeneeded = () => {
            open.result.createObjectStore('cold').put('keep', 1);
            open.result.createObjectStore('hot');
          };
          open.onsuccess = () => {
            const db = open.result;
            const scope = ['hot', 'cold'];
            const readOnlyWork = db.transaction(scope, 'readwrite');
            readOnlyWork.objectStore('cold').get(1);
            const write = db.transaction(scope, 'readwrite');
            write.objectStore('hot').put('committed', 1);
            const rollback = db.transaction(scope, 'readwrite');
            rollback.objectStore('hot').put('rolled back', 1).onsuccess = () => rollback.abort();
            rollback.onabort = () => { db.close(); done = true; };
          };
        "#);
        wait(&engine, &mut page, "done === true");
    }
    assert_eq!(memory.calls.lock().unwrap().iter().filter(|call| call.starts_with("idb_save ")).count(), 2);

    let mut restarted = brokered(&broker);
    let mut page = page(&mut restarted, A);
    restarted.eval_in_page(&mut page, r#"
      var values;
      const open = indexedDB.open('partial');
      open.onsuccess = () => {
        const tx = open.result.transaction(['cold', 'hot']);
        const cold = tx.objectStore('cold').get(1);
        const hot = tx.objectStore('hot').get(1);
        tx.oncomplete = () => { values = [cold.result, hot.result].join(); open.result.close(); };
      };
    "#);
    wait(&restarted, &mut page, "values === 'keep,committed'");
}

#[test]
fn indexed_db_broker_rebases_disjoint_writers_and_queues_a_conflicting_reader() {
    let scratch = Scratch::new();
    let broker: Arc<dyn StorageBroker> = file_broker(&scratch.0);
    let mut first = brokered(&broker);
    let mut second = brokered(&broker);
    let mut a = page(&mut first, A);
    let mut b = page(&mut second, A);
    let setup = r#"
        var db, result, observed;
        const open = indexedDB.open('concurrent', 1);
        open.onupgradeneeded = () => {
          open.result.createObjectStore('left').put('initial', 1);
          open.result.createObjectStore('right').put('initial', 1);
        };
        open.onsuccess = () => { db = open.result; };
        function write(scope, store, value) {
          result = 'pending';
          const tx = db.transaction(scope, 'readwrite');
          for (const name of scope) {
            const read = tx.objectStore(name).get(1);
            if (name === 'left') read.onsuccess = () => { observed = read.result; };
          }
          tx.objectStore(store).put(value, 1);
          tx.oncomplete = () => { result = 'complete'; };
          tx.onabort = () => { result = tx.error.name; };
        }
    "#;
    first.eval_in_page(&mut a, setup);
    wait(&first, &mut a, "!!db");
    second.eval_in_page(&mut b, setup);
    wait(&second, &mut b, "!!db");

    // Start both before ticking either renderer. Each has pinned the same
    // browser revision, and the first commit changes only its own scope.
    first.eval_in_page(&mut a, "write(['left'], 'left', 'one')");
    second.eval_in_page(&mut b, "write(['right'], 'right', 'two')");
    wait(&first, &mut a, "result === 'complete'");
    wait(&second, &mut b, "result === 'complete'");

    first.eval_in_page(&mut a, "write(['left'], 'left', 'three')");
    second.eval_in_page(&mut b, "write(['left','right'], 'right', 'queued')");
    wait(&first, &mut a, "result === 'complete'");
    wait(&second, &mut b, "result === 'complete' && observed === 'three'");
    // A subsequent transaction can reuse the connection.
    second.eval_in_page(&mut b, "write(['right'], 'right', 'four')");
    wait(&second, &mut b, "result === 'complete'");
    drop((a, b, first, second, broker));

    let reopened: Arc<dyn StorageBroker> = file_broker(&scratch.0);
    let mut reader = brokered(&reopened);
    let mut p = page(&mut reader, A);
    reader.eval_in_page(&mut p, setup);
    wait(&reader, &mut p, "!!db");
    reader.eval_in_page(&mut p, r#"
        const tx = db.transaction(['left', 'right']);
        const l = tx.objectStore('left').get(1), r = tx.objectStore('right').get(1);
        tx.oncomplete = () => { result = [l.result, r.result].join(); };
    "#);
    wait(&reader, &mut p, "result === 'three,four'");
}

#[test]
fn indexed_db_stale_writer_cannot_replace_a_recreated_database() {
    let scratch = Scratch::new();
    let broker: Arc<dyn StorageBroker> = file_broker(&scratch.0);
    let mut first = brokered(&broker);
    let mut second = brokered(&broker);
    let mut a = page(&mut first, A);
    let mut b = page(&mut second, A);
    let setup = r#"
        var db, outcome, connectionClosed = false;
        const open = indexedDB.open('recreated', 1);
        open.onupgradeneeded = () => open.result.createObjectStore('values').put('original', 1);
        open.onsuccess = () => { db = open.result; db.onclose = () => { connectionClosed = true; }; };
    "#;
    first.eval_in_page(&mut a, setup);
    wait(&first, &mut a, "!!db");
    first.eval_in_page(&mut a, r#"
        const tx = db.transaction('values', 'readwrite');
        tx.objectStore('values').put('before delete', 1);
        tx.oncomplete = () => { outcome = 'complete'; };
        tx.onabort = () => { outcome = tx.error && tx.error.name; };
    "#);

    second.eval_in_page(&mut b, r#"
        var rebuilt = false, verified;
        const remove = indexedDB.deleteDatabase('recreated');
        remove.onsuccess = () => {
          const open = indexedDB.open('recreated', 1);
          open.onupgradeneeded = () => open.result.createObjectStore('values').put('original', 1);
          open.onsuccess = () => { open.result.close(); rebuilt = true; };
        };
    "#);
    for _ in 0..4 { second.tick(&mut b); }
    assert_eq!(second.eval_in_page(&mut b, "rebuilt"), "false");
    wait(&first, &mut a, "outcome === 'complete'");
    wait(&second, &mut b, "rebuilt");
    first.eval_in_page(&mut a, r#"
        try {
            db.transaction('values', 'readwrite').objectStore('values').put('stale', 1);
        } catch (e) { outcome = e.name; }
    "#);
    wait(&first, &mut a, "outcome === 'InvalidStateError'");
    wait(&first, &mut a, "connectionClosed");
    second.eval_in_page(&mut b, r#"
        const check = indexedDB.open('recreated', 1);
        check.onsuccess = () => {
          const get = check.result.transaction('values').objectStore('values').get(1);
          get.onsuccess = () => { verified = get.result; check.result.close(); };
        };
    "#);
    wait(&second, &mut b, "verified === 'original'");
}

#[test]
fn indexed_db_failed_delta_keeps_the_file_and_revision_retryable() {
    use rabbithole_engine::{IdbChange, IdbChangeReply};
    let shared = shared();
    let mut remote = brokered(&shared.broker);
    let mut p = page(&mut remote, A);
    remote.eval_in_page(&mut p, IDB_WRITE);
    wait(&remote, &mut p, "finished === true");
    let name = r#""notes""#;
    let IdbChangeReply::Stale { revision, snapshot: original, .. } =
        shared.broker.idb_change(ORIGIN_A, name, 0, IdbChange::Check).unwrap()
    else { panic!("expected a snapshot"); };

    let dir = shared.dir.join("indexed-db");
    let filename = idb_files(&dir).into_keys().next().unwrap();
    let file = dir.join(filename);
    let backup = dir.join("original.backup");
    std::fs::rename(&file, &backup).unwrap();
    std::fs::create_dir(&file).unwrap(); // Refuse the atomic replacement at rename.
    remote.eval_in_page(&mut p, r#"
        var db, outcome;
        const reopen = indexedDB.open('notes');
        reopen.onsuccess = () => { db = reopen.result; };
        function write() {
          outcome = '';
          const tx = db.transaction('records', 'readwrite');
          tx.objectStore('records').put({id: 1, name: 'changed'});
          tx.oncomplete = () => { outcome = 'complete'; };
          tx.onabort = () => { outcome = tx.error.name; };
        }
    "#);
    wait(&remote, &mut p, "!!db");
    remote.eval_in_page(&mut p, "write()");
    wait(&remote, &mut p, "outcome === 'UnknownError'");
    assert_eq!(shared.registry.snapshots(ORIGIN_A)[0].1, original);
    assert_eq!(std::fs::read(&backup).unwrap(), original);
    assert!(matches!(shared.broker.idb_change(ORIGIN_A, name, revision, IdbChange::Check).unwrap(),
        IdbChangeReply::Applied { revision: current, .. } if current == revision));

    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(backup, &file).unwrap();
    remote.eval_in_page(&mut p, "write()");
    wait(&remote, &mut p, "outcome === 'complete'");
    assert_ne!(std::fs::read(file).unwrap(), original);
}

const ORIGIN_A: &str = "http://a.example.test";

/// The browser process's own objects, a broker wrapping them, and a
/// non-brokered engine sharing the same objects (a thread-mode tab).
struct Shared {
    _scratch: Scratch,
    dir: PathBuf,
    local: Arc<Mutex<LocalStorage>>,
    registry: IndexedDbRegistry,
    broker: Arc<dyn StorageBroker>,
}

fn shared() -> Shared {
    let scratch = Scratch::new();
    let dir = scratch.0.clone();
    let local = Arc::new(Mutex::new(LocalStorage::load(dir.join("localstorage.txt"))));
    let registry = IndexedDbRegistry::open(dir.join("indexed-db")).unwrap();
    let broker: Arc<dyn StorageBroker> = Arc::new(FileStorageBroker::shared(local.clone(), registry.clone()));
    Shared { _scratch: scratch, dir, local, registry, broker }
}

fn direct(shared: &Shared) -> Engine {
    let mut engine = engine();
    engine.share_local_storage(shared.local.clone());
    engine.indexed_db = shared.registry.clone();
    engine
}

#[test]
fn brokered_and_direct_engines_share_local_storage_immediately() {
    let shared = shared();
    let mut remote = brokered(&shared.broker);
    let mut tab = direct(&shared);

    // A write made by the non-brokered tab before the renderer touches the origin.
    let mut direct_a = page(&mut tab, A);
    tab.eval_in_page(&mut direct_a, "localStorage.setItem('from-tab', '1')");
    let mut remote_a = page(&mut remote, A);
    assert_eq!(remote.eval_in_page(&mut remote_a, "localStorage.getItem('from-tab')"), "'1'");

    // Writes by the brokered engine are visible to the tab at once, without any flush.
    remote.eval_in_page(&mut remote_a, "localStorage.setItem('from-remote', '2')");
    assert_eq!(tab.eval_in_page(&mut direct_a, "localStorage.getItem('from-remote')"), "'2'");
    remote.eval_in_page(&mut remote_a, "localStorage.removeItem('from-tab')");
    assert_eq!(tab.eval_in_page(&mut direct_a, "String(localStorage.getItem('from-tab'))"), "'null'");

    // The data is the App's own object; a save point (or flush) persists it.
    assert_eq!(shared.local.lock().unwrap().get(ORIGIN_A, "from-remote").as_deref(), Some("2"));
    shared.local.lock().unwrap().save().unwrap();
    assert!(std::fs::read_to_string(shared.dir.join("localstorage.txt")).unwrap().contains("from-remote"));
}

#[test]
fn flush_writes_brokered_local_storage_changes() {
    let scratch = Scratch::new();
    let file = file_broker(&scratch.0);
    let broker: Arc<dyn StorageBroker> = file.clone();
    broker.local_set("http://a.example.test", "k", Some("v"));
    assert!(!scratch.0.join("localstorage.txt").exists());
    file.flush().unwrap();
    assert!(std::fs::read_to_string(scratch.0.join("localstorage.txt")).unwrap().contains("k\tv"));
}

#[test]
fn indexed_db_saved_through_the_broker_is_visible_to_a_direct_engine_and_on_disk() {
    let shared = shared();
    let mut remote = brokered(&shared.broker);
    let mut remote_page = page(&mut remote, A);
    remote.eval_in_page(&mut remote_page, IDB_WRITE);
    wait(&remote, &mut remote_page, "finished === true");

    let mut tab = direct(&shared);
    let mut tab_page = page(&mut tab, A);
    tab.eval_in_page(&mut tab_page, r#"
      var count = -1, version = -1;
      const request = indexedDB.open('notes');
      request.onsuccess = () => {
        const db = request.result; version = db.version;
        // The request succeeds before its transaction releases the read reservation.
        const tx = db.transaction('records');
        const get = tx.objectStore('records').count();
        tx.oncomplete = () => { count = get.result; db.close(); };
      };
    "#);
    wait(&tab, &mut tab_page, "count === 2 && version === 3");

    // The registry's snapshot bytes are the bytes of the one file on disk.
    let snapshots = shared.registry.snapshots(ORIGIN_A);
    assert_eq!(snapshots.len(), 1);
    // The database name is the serialized form the script layer uses as its key.
    assert_eq!(snapshots[0].0, "\"notes\"");
    let files = idb_files(&shared.dir.join("indexed-db"));
    assert_eq!(files.len(), 1);
    assert_eq!(files.values().next().unwrap(), &snapshots[0].1);

    // Deleting through the broker updates both memory and disk.
    shared.broker.idb_delete(ORIGIN_A, "\"notes\"").unwrap();
    assert!(shared.registry.snapshots(ORIGIN_A).is_empty());
    drop((remote_page, tab_page, remote, tab));
    let bytes_after = idb_files(&shared.dir.join("indexed-db"));
    assert!(bytes_after.values().all(|bytes| bytes != &snapshots[0].1));
}

#[test]
fn broker_rejects_snapshots_that_do_not_match_the_call_or_are_malformed() {
    let shared = shared();
    let mut remote = brokered(&shared.broker);
    let mut remote_page = page(&mut remote, A);
    remote.eval_in_page(&mut remote_page, IDB_WRITE);
    wait(&remote, &mut remote_page, "finished === true");
    let good = shared.registry.snapshots(ORIGIN_A).remove(0).1;
    let before = idb_files(&shared.dir.join("indexed-db"));

    // The embedded (origin, name) must equal the call's.
    assert!(shared.broker.idb_save("http://b.example.test", "notes", good.clone()).is_err());
    assert!(shared.broker.idb_save(ORIGIN_A, "\"other\"", good.clone()).is_err());
    // The plain, unserialized name does not match the embedded key either.
    assert!(shared.broker.idb_save(ORIGIN_A, "notes", good.clone()).is_err());

    // Malformed bytes never panic and are rejected.
    let mut trailing = good.clone();
    trailing.push(0);
    let mut huge_length = good[..7].to_vec();
    huge_length.extend_from_slice(&u64::MAX.to_le_bytes());
    let mut bad_header = good.clone();
    bad_header[0] ^= 0xff;
    let mut cases: Vec<Vec<u8>> = vec![Vec::new(), good[..7].to_vec(), huge_length, trailing, bad_header, vec![0xff; 64]];
    for cut in 0..good.len() {
        cases.push(good[..cut].to_vec());
    }
    for case in cases {
        assert!(shared.broker.idb_save(ORIGIN_A, "\"notes\"", case).is_err());
    }

    // Nothing changed in memory or on disk.
    assert_eq!(shared.registry.snapshots(ORIGIN_A), vec![("\"notes\"".to_string(), good.clone())]);
    assert_eq!(idb_files(&shared.dir.join("indexed-db")), before);
    // A valid snapshot for the right (origin, name) is still accepted.
    shared.broker.idb_save(ORIGIN_A, "\"notes\"", good).unwrap();
}

#[test]
fn indexed_db_two_renderers_and_direct_tab_serialize_writes_and_release_aborts() {
    let shared = shared();
    let another: Arc<dyn StorageBroker> = Arc::new(FileStorageBroker::shared(
        shared.local.clone(), shared.registry.clone(),
    ));
    let mut first = brokered(&shared.broker);
    let mut second = brokered(&another);
    let mut tab = direct(&shared);
    let mut a = page(&mut first, A);
    let mut b = page(&mut second, A);
    let mut local = page(&mut tab, A);
    let setup = r#"
        var db, outcome;
        const open = indexedDB.open('serial', 1);
        open.onupgradeneeded = () => {
          const rows = open.result.createObjectStore('rows', {autoIncrement:true});
          rows.createIndex('byName', 'name', {unique:true});
          open.result.createObjectStore('other', {autoIncrement:true});
        };
        open.onsuccess = () => { db = open.result; };
        function add(store, name, abort) {
          outcome = 'pending';
          const tx = db.transaction(store, 'readwrite');
          const request = tx.objectStore(store).add({name});
          if (abort) request.onsuccess = () => tx.abort();
          tx.oncomplete = () => { outcome = request.result; };
          tx.onabort = () => { outcome = 'abort'; };
        }
    "#;
    for (engine, page) in [(&mut first, &mut a), (&mut second, &mut b), (&mut tab, &mut local)] {
        engine.eval_in_page(page, setup);
        wait(engine, page, "!!db");
    }

    first.eval_in_page(&mut a, "add('rows', 'first', false)");
    tab.eval_in_page(&mut local, "add('rows', 'second', true)");
    second.eval_in_page(&mut b, "add('other', 'independent', false)");
    wait(&second, &mut b, "outcome === 1");
    second.eval_in_page(&mut b, "add('rows', 'second', false)");
    wait(&first, &mut a, "outcome === 1");
    wait(&tab, &mut local, "outcome === 'abort'");
    wait(&second, &mut b, "outcome === 2");
    tab.eval_in_page(&mut local, r#"
        const tx = db.transaction('rows');
        const index = tx.objectStore('rows').index('byName');
        const firstKey = index.getKey('first');
        const secondKey = index.getKey('second');
        tx.oncomplete = () => { outcome = [firstKey.result, secondKey.result].join(); };
    "#);
    wait(&tab, &mut local, "outcome === '1,2'");
}

#[cfg(unix)]
#[test]
fn indexed_db_segmented_broker_migrates_a_v1_store_and_reopens_after_restart() {
    let dir = Scratch::new();
    let path = dir.0.join("indexed-db");
    {
        let broker: Arc<dyn StorageBroker> = file_broker(&dir.0);
        let mut engine = brokered(&broker);
        let mut p = page(&mut engine, A);
        engine.eval_in_page(&mut p, IDB_WRITE);
        wait(&engine, &mut p, "finished === true");
    }
    let before = idb_files(&path);
    assert_eq!(before.len(), 1);
    assert!(before.values().all(|v| v.starts_with(b"RHIDB\0\x01")));
    {
        let registry = IndexedDbRegistry::open_segmented(path.clone()).unwrap();
        let broker: Arc<dyn StorageBroker> = Arc::new(FileStorageBroker::shared(Default::default(), registry));
        let mut engine = brokered(&broker);
        let mut p = page(&mut engine, A);
        engine.eval_in_page(&mut p, r#"
          var db, outcome;
          const open = indexedDB.open('notes');
          open.onsuccess = () => { db = open.result; };
        "#);
        wait(&engine, &mut p, "!!db");
        assert_eq!(before, idb_files(&path));
        engine.eval_in_page(&mut p, r#"
          const tx = db.transaction('records', 'readwrite');
          const add = tx.objectStore('records').add({name: 'three'});
          tx.oncomplete = () => { db.close(); outcome = add.result; };
        "#);
        wait(&engine, &mut p, "outcome === 3");
        assert!(idb_files(&path).values().all(|v| v.starts_with(b"RHIDB\0\x02")));
    }
    let broker: Arc<dyn StorageBroker> = file_broker(&dir.0);
    let mut engine = brokered(&broker);
    let mut p = page(&mut engine, A);
    engine.eval_in_page(&mut p, r#"
        var names;
        const open = indexedDB.open('notes');
        open.onsuccess = () => {
          const tx = open.result.transaction('records');
          const all = tx.objectStore('records').getAll();
          tx.oncomplete = () => { names = all.result.map(row => row.name).join(); open.result.close(); };
        };
    "#);
    wait(&engine, &mut p, "names === 'one,two,three'");
}
