//! Browser-owned image storage for macOS renderer IPC. Each approved grant
//! pays for one allocation, used in turn by the receiver and the compositor.

use std::mem::{size_of, take};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub(super) const MAX_CHUNK: usize = 64 * 1024;

#[derive(Clone)]
pub(super) struct ChunkBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl ChunkBudget {
    pub(super) fn new(limit: usize) -> Self {
        Self { used: Arc::new(AtomicUsize::new(0)), limit }
    }

    fn reserve(&self, bytes: usize) -> Option<Reservation> {
        self.used.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            used.checked_add(bytes).filter(|sum| *sum <= self.limit)
        }).ok()?;
        Some(Reservation { used: self.used.clone(), bytes })
    }

    #[cfg(test)]
    pub(super) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

struct Reservation {
    used: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(super) trait ChunkElement: Copy {
    fn append(data: &mut Vec<Self>, offset: usize, bytes: &[u8]);
}

impl ChunkElement for u8 {
    fn append(data: &mut Vec<Self>, _offset: usize, bytes: &[u8]) {
        data.extend_from_slice(bytes);
    }
}

impl ChunkElement for u32 {
    fn append(data: &mut Vec<Self>, offset: usize, mut bytes: &[u8]) {
        // A fragment may start in the last, partially received pixel.
        let filled = offset % 4;
        if filled != 0 {
            let last = &mut data[offset / 4];
            let mut word = last.to_ne_bytes();
            let n = (4 - filled).min(bytes.len());
            word[filled..filled + n].copy_from_slice(&bytes[..n]);
            *last = u32::from_ne_bytes(word);
            bytes = &bytes[n..];
        }
        // (With the size in the type this is one copy of memory wherever the
        // compiler puts the loop; `chunks_exact` was a pixel at a time in some builds.)
        let (words, tail) = bytes.as_chunks::<4>();
        data.extend(words.iter().map(|word| u32::from_ne_bytes(*word)));
        if !tail.is_empty() {
            let mut word = [0; 4];
            word[..tail.len()].copy_from_slice(tail);
            data.push(u32::from_ne_bytes(word));
        }
    }
}

struct Slot<T> {
    available: Mutex<Option<Vec<T>>>,
    // The charge lasts until both the grant and its last image have gone.
    reservation: Reservation,
}

struct Pending<T> {
    data: Vec<T>,
    total: usize,
    received: usize,
}

pub(super) struct ChunkGrant<T> {
    pending: Option<Pending<T>>,
    slot: Arc<Slot<T>>,
}

impl<T: ChunkElement> ChunkGrant<T> {
    pub(super) fn new(budget: &ChunkBudget, capacity: usize) -> Option<Self> {
        if capacity == 0 || capacity % 4 != 0 {
            return None;
        }
        let reservation = budget.reserve(capacity)?;
        let mut storage = Vec::new();
        storage.try_reserve_exact(capacity / size_of::<T>()).ok()?;
        let slot = Slot { available: Mutex::new(Some(storage)), reservation };
        Some(Self { pending: None, slot: Arc::new(slot) })
    }

    /// The capacity authorized by the browser, in bytes.
    pub(super) fn len(&self) -> usize {
        self.slot.reservation.bytes
    }

    /// Accept the next consecutive bytes of one image. The browser's grant
    /// bounds the total, and the same total must accompany every fragment.
    pub(super) fn push(&mut self, total: usize, offset: usize, bytes: &[u8]) -> bool {
        if total == 0 || total % 4 != 0 || total > self.len() || bytes.is_empty()
            || bytes.len() > MAX_CHUNK || offset > total || bytes.len() > total - offset
        {
            return false;
        }
        let pending = match self.pending {
            Some(ref mut pending) => pending,
            None => {
                if offset != 0 {
                    return false;
                }
                let mut available = self.slot.available.lock().unwrap_or_else(|e| e.into_inner());
                let Some(data) = available.take() else { return false };
                self.pending.insert(Pending { data, total, received: 0 })
            }
        };
        if pending.received != offset || pending.total != total {
            return false;
        }
        T::append(&mut pending.data, offset, bytes);
        pending.received += bytes.len();
        true
    }

    /// Hand a complete image to the compositor, retaining its allocation and
    /// charge until that consumer releases it.
    pub(super) fn finish(&mut self, exact_bytes: usize) -> Option<ChunkImage<T>> {
        let pending = self.pending.as_ref()?;
        if pending.total != exact_bytes || pending.received != exact_bytes {
            return None;
        }
        let data = self.pending.take()?.data;
        Some(ChunkImage { data, slot: self.slot.clone() })
    }
}

pub(super) struct ChunkImage<T> {
    data: Vec<T>,
    slot: Arc<Slot<T>>,
}

impl<T> ChunkImage<T> {
    pub(super) fn as_slice(&self) -> &[T] {
        &self.data
    }
}

impl<T> Drop for ChunkImage<T> {
    fn drop(&mut self) {
        let mut data = take(&mut self.data);
        data.clear();
        // Return the same allocation to the grant for the next image.
        *self.slot.available.lock().unwrap_or_else(|e| e.into_inner()) = Some(data);
    }
}

pub(super) type FramePixels = ChunkImage<u32>;
pub(super) type VideoPixels = ChunkImage<u8>;

#[cfg(test)]
mod tests {
    use super::*;

    /// The pixels arrive whole whatever the size of the fragments, also when
    /// one ends or starts inside a pixel, and the storage serves the next image.
    #[test]
    fn fragments_of_any_size_make_the_same_pixels() {
        let pixels: Vec<u32> = (0..257u32).map(|i| 0xff01_2345 ^ i.rotate_right(11)).collect();
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let budget = ChunkBudget::new(bytes.len());
        let mut grant = ChunkGrant::<u32>::new(&budget, bytes.len()).unwrap();
        for size in [1, 2, 3, 4, 5, 7, 64, 1021, bytes.len()] {
            let mut offset = 0;
            for part in bytes.chunks(size) {
                assert!(grant.push(bytes.len(), offset, part), "fragments of {size} bytes");
                offset += part.len();
            }
            let image = grant.finish(bytes.len()).unwrap();
            assert_eq!(image.as_slice(), pixels, "fragments of {size} bytes");
        }
        drop(grant);
        assert_eq!(budget.used(), 0);
    }
}
