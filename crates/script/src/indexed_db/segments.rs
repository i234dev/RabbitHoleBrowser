//! RHIDB v2. A checksummed manifest replaces the canonical .idb file only
//! after every segment it references is durable. A live transaction holds
//! immutable Arc<str> values, so it never needs an obsolete file on disk.

use super::{
    invalid_snapshot, read_number, read_snapshot, read_string, write_string, Committed, Disk, File,
    Stores, MAX_ORIGIN_BYTES,
};
use rabbithole_net::storage_io::atomic_write;
use ring::digest::{digest, SHA256};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

const HEADER: &[u8] = b"RHIDB\0\x02";
type Hash = [u8; 32];
type Key = (String, String);

#[derive(Debug, Default)]
pub(super) struct Segments {
    pub(super) enabled: bool,
    active: RefCell<BTreeMap<PathBuf, Manifest>>,
    needs_collection: Cell<bool>,
    #[cfg(test)]
    fail: Cell<Option<Failure>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Failure {
    Store,
    BeforeBarrier,
    Manifest,
    AfterRename,
}

#[derive(Debug, Default)]
struct Manifest {
    generation: u64,
    stores: BTreeMap<String, (Weak<str>, Hash)>,
}

impl Segments {
    pub(super) fn uses_manifest(&self, path: &Path) -> bool {
        self.enabled || self.active.borrow().contains_key(path)
    }
}

fn hash(bytes: &[u8]) -> Hash {
    digest(&SHA256, bytes).as_ref().try_into().unwrap()
}

fn segment_path(path: &Path, id: &Hash) -> PathBuf {
    let mut suffix = String::with_capacity(68);
    for b in id {
        write!(suffix, "{b:02x}").unwrap();
    }
    suffix.push_str(".seg");
    path.with_extension(suffix)
}

impl Manifest {
    fn paths(&self, path: &Path) -> BTreeSet<PathBuf> {
        self.stores
            .values()
            .map(|(_, id)| segment_path(path, id))
            .collect()
    }
}

// Recognize only our own segment names and atomic_write's sibling temporaries.
fn owned_file(name: &str) -> bool {
    fn is_digest(s: &str) -> bool {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }
    let temporary = name.starts_with('.');
    let name = if temporary {
        let mut parts = name[1..].rsplitn(4, '.');
        if parts.next() != Some("tmp")
            || parts.next().and_then(|n| n.parse::<u64>().ok()).is_none()
            || parts.next().and_then(|n| n.parse::<u32>().ok()).is_none()
        {
            return false;
        }
        parts.next().unwrap_or_default()
    } else {
        name
    };
    let Some((db, rest)) = name.split_once('.') else {
        return false;
    };
    is_digest(db)
        && ((temporary && rest == "idb") || rest.strip_suffix(".seg").is_some_and(is_digest))
}

impl Disk {
    pub(super) fn read_database(&self, path: &Path) -> io::Result<(Key, Committed)> {
        let bytes = fs::read(path)?;
        if !bytes.starts_with(HEADER) {
            return read_snapshot(&bytes);
        }
        let (body, checksum) = bytes
            .split_at_checked(bytes.len().saturating_sub(32))
            .ok_or_else(invalid_snapshot)?;
        if checksum != hash(body) {
            return Err(invalid_snapshot());
        }
        let mut reader = body.strip_prefix(HEADER).ok_or_else(invalid_snapshot)?;
        let key = (read_string(&mut reader)?, read_string(&mut reader)?);
        if self.path(&key) != path {
            return Err(invalid_snapshot());
        }
        let generation = read_number(&mut reader)?;
        let version = read_number(&mut reader)?;
        let count = read_number(&mut reader)?;
        if generation == 0 || version >= 1 << 53 || (version == 0 && count != 0) {
            return Err(invalid_snapshot());
        }
        let mut manifest = Manifest {
            generation,
            ..Manifest::default()
        };
        let mut stores = Stores::new();
        // Charge every reference, including duplicate contents, against the
        // logical v1 quota before allocating potentially large store values.
        let mut size = super::STORAGE_HEADER.len() + 32 + key.0.len() + key.1.len();
        for _ in 0..count {
            let name = read_string(&mut reader)?;
            let len = usize::try_from(read_number(&mut reader)?).map_err(|_| invalid_snapshot())?;
            size = size.saturating_add(16 + name.len()).saturating_add(len);
            if size > MAX_ORIGIN_BYTES || stores.contains_key(&name) {
                return Err(invalid_snapshot());
            }
            let mut id = [0; 32];
            reader.read_exact(&mut id)?;
            let segment = segment_path(path, &id);
            let meta = fs::symlink_metadata(&segment)?;
            if !meta.is_file() || meta.len() != len as u64 {
                return Err(invalid_snapshot());
            }
            let data = fs::read_to_string(segment)?;
            if data.len() != len || hash(data.as_bytes()) != id {
                return Err(invalid_snapshot());
            }
            let data: Arc<str> = Arc::from(data);
            manifest
                .stores
                .insert(name.clone(), (Arc::downgrade(&data), id));
            stores.insert(name, data);
        }
        if !reader.is_empty() {
            return Err(invalid_snapshot());
        }
        self.segments
            .active
            .borrow_mut()
            .insert(path.to_owned(), manifest);
        Ok((key, Committed { version, stores }))
    }

    /// Run only after every manifest has loaded under the exclusive profile
    /// lock. A failed cleanup gates subsequent segmented writes, bounding
    /// abandoned data to one interrupted publication per open registry.
    pub(super) fn recover_segments(&self) -> io::Result<()> {
        let active = self.segments.active.borrow();
        if !self.segments.enabled && active.is_empty() {
            return Ok(());
        }
        File::open(&self.dir)?.sync_all()?;
        let live: BTreeSet<_> = active.iter().flat_map(|(p, m)| m.paths(p)).collect();
        for item in fs::read_dir(&self.dir)? {
            let item = item?;
            if item.file_name().to_str().is_some_and(owned_file)
                && item.file_type()?.is_file()
                && !live.contains(&item.path())
            {
                fs::remove_file(item.path())?;
            }
        }
        self.segments.needs_collection.set(false);
        Ok(())
    }

    pub(super) fn save_segments(&self, key: &Key, data: &Committed) -> io::Result<()> {
        // An older profile can already exceed today's quota. Do not migrate
        // it to a manifest whose segment reads would exceed the loader bound.
        if data.bytes(&key.0, &key.1) > MAX_ORIGIN_BYTES {
            return Err(io::ErrorKind::StorageFull.into());
        }
        if self.segments.needs_collection.get() {
            self.recover_segments()?;
        }
        let path = self.path(key);
        let mut active = self.segments.active.borrow_mut();
        let previous = active.get(&path);
        let generation = previous
            .map_or(0, |m| m.generation)
            .checked_add(1)
            .ok_or_else(invalid_snapshot)?;
        let mut next = Manifest {
            generation,
            ..Manifest::default()
        };
        let mut obsolete = previous.map(|m| m.paths(&path)).unwrap_or_default();
        let mut required = BTreeSet::new();
        let mut bytes = HEADER.to_vec();
        write_string(&mut bytes, &key.0)?;
        write_string(&mut bytes, &key.1)?;
        bytes.extend(generation.to_le_bytes());
        bytes.extend(data.version.to_le_bytes());
        bytes.extend((data.stores.len() as u64).to_le_bytes());

        self.segments.needs_collection.set(true);
        for (name, value) in &data.stores {
            let weak = Arc::downgrade(value);
            let id = previous
                .and_then(|m| m.stores.get(name))
                .filter(|(old, _)| old.ptr_eq(&weak))
                .map_or_else(|| hash(value.as_bytes()), |(_, id)| *id);
            let segment = segment_path(&path, &id);
            if required.insert(id) && !obsolete.remove(&segment) {
                atomic_write(&segment, |file| {
                    #[cfg(test)]
                    if self.segments.fail.get() == Some(Failure::Store) {
                        file.write_all(b"partial")?;
                        return Err(io::ErrorKind::StorageFull.into());
                    }
                    file.write_all(value.as_bytes())
                })?;
            }
            next.stores.insert(name.clone(), (weak, id));
            write_string(&mut bytes, name)?;
            bytes.extend((value.len() as u64).to_le_bytes());
            bytes.extend(id);
        }
        bytes.extend(hash(&bytes));
        let dir = File::open(&self.dir)?;
        #[cfg(test)]
        if self.segments.fail.get() == Some(Failure::BeforeBarrier) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        dir.sync_all()?;
        atomic_write(&path, |file| {
            #[cfg(test)]
            if self.segments.fail.get() == Some(Failure::Manifest) {
                file.write_all(HEADER)?;
                return Err(io::ErrorKind::StorageFull.into());
            }
            file.write_all(&bytes)
        })?;
        active.insert(path, next);
        #[cfg(test)]
        if self.segments.fail.get() == Some(Failure::AfterRename) {
            return Ok(());
        }
        // After publication never report an abort. If the directory barrier
        // fails, retain both generations until recovery can sync the rename.
        if dir.sync_all().is_ok() && obsolete.into_iter().all(|p| fs::remove_file(p).is_ok()) {
            self.segments.needs_collection.set(false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{encode_snapshot, IndexedDbRegistry};
    use super::*;
    use std::{
        os::unix::fs::MetadataExt,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Profile(PathBuf);
    impl Profile {
        fn new() -> Self {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir =
                std::env::temp_dir().join(format!("rh-segments-{}-{time}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            Disk::open(self.0.clone()).unwrap().path(&key())
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key() -> Key {
        ("https://origin.test".into(), "notes".into())
    }

    fn state(value: &str) -> Committed {
        Committed {
            version: 3,
            stores: BTreeMap::from([
                ("hot".into(), Arc::from(value)),
                ("cold".into(), Arc::from("a".repeat(128 * 1024))),
            ]),
        }
    }

    #[test]
    fn indexeddb_migrates_on_first_write_and_keeps_cold_segment() {
        let dir = Profile::new();
        let path = dir.path();
        let (origin, name) = key();
        let old = encode_snapshot(&key(), &state("old"));
        IndexedDbRegistry::open(dir.0.clone())
            .unwrap()
            .store_snapshot(&origin, &name, &old)
            .unwrap();
        let registry = IndexedDbRegistry::open_segmented(dir.0.clone()).unwrap();
        assert_eq!(registry.snapshots(&origin)[0].1, old);
        assert_eq!(fs::read(&path).unwrap(), old);
        let first = encode_snapshot(&key(), &state("a"));
        registry.store_snapshot(&origin, &name, &first).unwrap();
        let manifest = fs::read(&path).unwrap();
        assert!(read_snapshot(&manifest).is_err());
        assert!(manifest.starts_with(HEADER));
        let cold = segment_path(&path, &hash(&vec![b'a'; 128 * 1024]));
        let pinned = File::open(&cold).unwrap();
        let last = encode_snapshot(&key(), &state("a much longer value"));
        registry.store_snapshot(&origin, &name, &last).unwrap();
        assert_eq!(
            fs::metadata(&cold).unwrap().ino(),
            pinned.metadata().unwrap().ino()
        );
        assert!(!segment_path(&path, &hash(b"a")).exists());
        assert!(fs::metadata(&path).unwrap().len() < 512);
        drop(registry);
        let reopened = IndexedDbRegistry::open(dir.0.clone()).unwrap();
        assert_eq!(reopened.snapshots(&origin)[0].1, last);
        reopened.remove_snapshot(&origin, &name).unwrap();
        drop(reopened);
        assert!(!cold.exists());
        assert!(IndexedDbRegistry::open(dir.0.clone())
            .unwrap()
            .snapshots(&origin)
            .is_empty());
    }

    #[test]
    fn indexeddb_recovery_keeps_one_generation_and_removes_only_owned_orphans() {
        for failure in [
            Failure::Store,
            Failure::BeforeBarrier,
            Failure::Manifest,
            Failure::AfterRename,
        ] {
            for migrate in [true, false] {
                let dir = Profile::new();
                let path = dir.path();
                let mut disk = Disk::open(dir.0.clone()).unwrap();
                disk.segments.enabled = !migrate;
                disk.save(&key(), &state("old")).unwrap();
                disk.segments.enabled = true;
                let before = fs::read(&path).unwrap();
                disk.segments.fail.set(Some(failure));
                let published = failure == Failure::AfterRename;
                let result = disk.save(&key(), &state("new"));
                if published {
                    result.unwrap();
                } else {
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
                    assert_eq!(fs::read(&path).unwrap(), before);
                }
                drop(disk);
                let temp = dir.0.join(format!(
                    ".{}.1.2.tmp",
                    path.file_name().unwrap().to_str().unwrap()
                ));
                fs::write(&temp, HEADER).unwrap();
                let unrelated = dir.0.join("unrelated.seg");
                fs::write(&unrelated, b"keep").unwrap();
                let registry = IndexedDbRegistry::open_segmented(dir.0.clone()).unwrap();
                let expected = if published { "new" } else { "old" };
                assert_eq!(
                    registry.snapshots(&key().0)[0].1,
                    encode_snapshot(&key(), &state(expected))
                );
                assert!(!temp.exists());
                assert!(unrelated.exists());
                let discarded = if published { "old" } else { "new" };
                assert!(!segment_path(&path, &hash(discarded.as_bytes())).exists());
            }
        }
    }

    #[test]
    fn indexeddb_rejects_mixed_or_corrupt_segments_and_metadata() {
        let dir = Profile::new();
        let path = dir.path();
        let mut disk = Disk::open(dir.0.clone()).unwrap();
        disk.segments.enabled = true;
        disk.save(&key(), &state("one")).unwrap();
        drop(disk);
        let segment = segment_path(&path, &hash(b"one"));
        fs::write(&segment, b"two").unwrap();
        assert!(IndexedDbRegistry::open(dir.0.clone()).is_err());
        fs::remove_file(&segment).unwrap();
        assert!(IndexedDbRegistry::open(dir.0.clone()).is_err());
        fs::write(&segment, b"one").unwrap();
        let mut manifest = fs::read(&path).unwrap();
        manifest[HEADER.len() + 8] ^= 1;
        fs::write(&path, manifest).unwrap();
        assert!(IndexedDbRegistry::open(dir.0.clone()).is_err());
        assert!(segment.exists());
    }
}
