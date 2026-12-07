use hv_core::DecodedImage;
use hv_vfs::ImageContainer;
use lru::LruCache;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Unique key identifying an image in a specific container generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub generation: u64,
    pub index: usize,
}

/// Immediate lookup result returned to the UI thread.
#[derive(Debug, Clone)]
pub enum CacheLookup {
    Hit(Arc<DecodedImage>),
    Loading,
    Error(String),
}

struct CacheInner {
    lru: LruCache<CacheKey, Arc<DecodedImage>>,
    current_bytes: usize,
    max_bytes: usize,
    in_flight: HashSet<CacheKey>,
    errors: HashMap<CacheKey, String>,
}

impl CacheInner {
    fn new(max_bytes: usize) -> Self {
        // Generous entry cap; eviction is primarily governed by `max_bytes`.
        let cap = NonZeroUsize::new(256).unwrap();
        Self {
            lru: LruCache::new(cap),
            current_bytes: 0,
            max_bytes: max_bytes.max(32 * 1024 * 1024),
            in_flight: HashSet::new(),
            errors: HashMap::new(),
        }
    }

    fn insert(&mut self, key: CacheKey, image: Arc<DecodedImage>, active_key: CacheKey) {
        self.in_flight.remove(&key);
        self.errors.remove(&key);

        let added_bytes = image.byte_size();
        // Use `push` instead of `put` so both duplicate-key replacements AND capacity-cap
        // auto-evictions return the evicted entry and keep `current_bytes` exact.
        if let Some((_, evicted)) = self.lru.push(key, image) {
            self.current_bytes = self.current_bytes.saturating_sub(evicted.byte_size());
        }
        self.current_bytes = self.current_bytes.saturating_add(added_bytes);

        // Evict least-recently-used entries until under memory budget,
        // preserving at least the active image.
        while self.current_bytes > self.max_bytes && self.lru.len() > 1 {
            if let Some((oldest_key, _)) = self.lru.peek_lru()
                && *oldest_key == active_key
            {
                // Promote active key and try evicting the next oldest.
                let k = *oldest_key;
                self.lru.promote(&k);
                continue;
            }
            if let Some((_, evicted)) = self.lru.pop_lru() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.byte_size());
            } else {
                break;
            }
        }
    }

    fn clear_all(&mut self) {
        self.lru.clear();
        self.current_bytes = 0;
        self.in_flight.clear();
        self.errors.clear();
    }
}

pub type WakeCallback = Arc<dyn Fn(CacheKey) + Send + Sync>;

/// Multi-threaded N±k prefetching decoder + memory-bounded LRU RAM cache.
pub struct ImageCacheManager {
    inner: Arc<Mutex<CacheInner>>,
    pool: rayon::ThreadPool,
    generation: Arc<AtomicU64>,
    active_index: Arc<AtomicUsize>,
    prefetch_ahead: usize,
    prefetch_behind: usize,
    monitor_icc: Arc<RwLock<Option<Arc<Vec<u8>>>>>,
    wake_cb: WakeCallback,
}

impl ImageCacheManager {
    pub fn new(
        max_memory_mb: usize,
        prefetch_ahead: usize,
        prefetch_behind: usize,
        wake_cb: WakeCallback,
    ) -> Self {
        let max_bytes = max_memory_mb.saturating_mul(1024 * 1024);
        let threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 6))
            .unwrap_or(4);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|idx| format!("hv-decoder-{idx}"))
            .panic_handler(|_| {
                tracing::error!("Recovered from unexpected panic in hv-decoder worker thread");
            })
            .build()
            .expect("failed to build decoder thread pool");

        Self {
            inner: Arc::new(Mutex::new(CacheInner::new(max_bytes))),
            pool,
            generation: Arc::new(AtomicU64::new(1)),
            active_index: Arc::new(AtomicUsize::new(0)),
            prefetch_ahead,
            prefetch_behind,
            monitor_icc: Arc::new(RwLock::new(None)),
            wake_cb,
        }
    }

    /// Updates the target monitor ICC profile used for decoding.
    /// Returns `true` if the profile bytes changed (caller should reset cache & reload).
    pub fn set_monitor_icc(&self, icc: Option<Arc<Vec<u8>>>) -> bool {
        let Ok(mut guard) = self.monitor_icc.write() else {
            return false;
        };
        let same = match (guard.as_deref(), icc.as_deref()) {
            (None, None) => true,
            (Some(a), Some(b)) => a.as_slice() == b.as_slice(),
            _ => false,
        };
        if same {
            return false;
        }
        *guard = icc;
        true
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Invalidates all cached entries and cancels in-flight jobs (e.g. when switching folders).
    pub fn reset_generation(&self) -> u64 {
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear_all();
        }
        next_gen
    }

    /// Returns cached image bytes currently held in RAM.
    pub fn cached_bytes(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.current_bytes)
            .unwrap_or(0)
    }

    /// Queries the cache for `index` without spawning new prefetch work.
    pub fn get(&self, index: usize) -> CacheLookup {
        let key = CacheKey {
            generation: self.generation(),
            index,
        };
        let Ok(mut guard) = self.inner.lock() else {
            return CacheLookup::Loading;
        };
        if let Some(img) = guard.lru.get(&key) {
            return CacheLookup::Hit(Arc::clone(img));
        }
        if let Some(err) = guard.errors.get(&key) {
            return CacheLookup::Error(err.clone());
        }
        CacheLookup::Loading
    }

    /// Requests `center` image and asynchronously prefetches `center + 1..=ahead` and `center - 1..=behind`.
    pub fn request_and_prefetch(
        &self,
        container: &Arc<dyn ImageContainer>,
        center: usize,
    ) -> CacheLookup {
        let total = container.len();
        if total == 0 || center >= total {
            return CacheLookup::Error("No image at requested index".to_string());
        }

        let generation = self.generation();
        self.active_index.store(center, Ordering::Release);

        // Priority order: center first, then alternating ahead/behind (N+1, N-1, N+2, N-2, ...)
        let mut schedule = Vec::with_capacity(1 + self.prefetch_ahead + self.prefetch_behind);
        schedule.push(center);
        let max_dist = self.prefetch_ahead.max(self.prefetch_behind);
        for d in 1..=max_dist {
            if d <= self.prefetch_ahead && center + d < total {
                schedule.push(center + d);
            }
            if d <= self.prefetch_behind && center >= d {
                schedule.push(center - d);
            }
        }

        let mut center_result = CacheLookup::Loading;
        let mut to_spawn = Vec::new();

        {
            let Ok(mut guard) = self.inner.lock() else {
                return CacheLookup::Loading;
            };

            for (pos, &idx) in schedule.iter().enumerate() {
                let key = CacheKey {
                    generation,
                    index: idx,
                };
                if let Some(img) = guard.lru.get(&key) {
                    if pos == 0 {
                        center_result = CacheLookup::Hit(Arc::clone(img));
                    }
                    continue;
                }
                if let Some(err) = guard.errors.get(&key) {
                    if pos == 0 {
                        center_result = CacheLookup::Error(err.clone());
                    }
                    continue;
                }
                if guard.in_flight.insert(key) {
                    to_spawn.push(key);
                }
            }
        }

        for key in to_spawn {
            self.spawn_decode(Arc::clone(container), key);
        }

        center_result
    }

    fn spawn_decode(&self, container: Arc<dyn ImageContainer>, key: CacheKey) {
        let inner = Arc::clone(&self.inner);
        let gen_atomic = Arc::clone(&self.generation);
        let active_atomic = Arc::clone(&self.active_index);
        let monitor_icc = self
            .monitor_icc
            .read()
            .ok()
            .and_then(|g| g.clone());
        let wake = Arc::clone(&self.wake_cb);
        let max_window = self.prefetch_ahead.max(self.prefetch_behind) + 2;

        self.pool.spawn(move || {
            // Skip stale jobs if user switched folders or jumped far away
            if gen_atomic.load(Ordering::Acquire) != key.generation {
                return;
            }
            let active = active_atomic.load(Ordering::Acquire);
            if key.index.abs_diff(active) > max_window {
                if let Ok(mut guard) = inner.lock() {
                    guard.in_flight.remove(&key);
                }
                return;
            }

            let ext_hint = container
                .entries()
                .get(key.index)
                .and_then(|e| std::path::Path::new(&e.name).extension())
                .and_then(|s| s.to_str())
                .map(|s| s.to_string());

            let decoded = container
                .read_bytes(key.index)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    // Check cancellation again before CPU decode
                    if gen_atomic.load(Ordering::Acquire) != key.generation {
                        return Err("cancelled".to_string());
                    }
                    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        hv_decoder::decode_image_with_options(
                            bytes.as_ref(),
                            hv_decoder::DecodeOptions {
                                ext: ext_hint.as_deref(),
                                monitor_icc: monitor_icc.as_deref().map(|v| v.as_slice()),
                                ..hv_decoder::DecodeOptions::default()
                            },
                        )
                    }));
                    match caught {
                        Ok(res) => res.map_err(|e| e.to_string()),
                        Err(_) => Err("Decoder panicked on malformed image".to_string()),
                    }
                });

            if gen_atomic.load(Ordering::Acquire) != key.generation {
                return;
            }

            let active_key = CacheKey {
                generation: key.generation,
                index: active_atomic.load(Ordering::Acquire),
            };

            if let Ok(mut guard) = inner.lock() {
                match decoded {
                    Ok(img) => {
                        guard.insert(key, Arc::new(img), active_key);
                    }
                    Err(err) => {
                        guard.in_flight.remove(&key);
                        if err != "cancelled" {
                            guard.errors.insert(key, err);
                        }
                    }
                }
            }

            wake(key);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hv_vfs::FolderContainer;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn prefetches_neighbors_into_lru_cache() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hv_cache_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        // Create 4 small valid PNG files (1x1 RGBA)
        let tiny_png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99,
            0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        for i in 1..=4 {
            std::fs::write(dir.join(format!("{i}.png")), tiny_png).unwrap();
        }

        let (folder, _) = FolderContainer::open_from_path(&dir).unwrap();
        let container: Arc<dyn ImageContainer> = Arc::new(folder);

        let woken = Arc::new(AtomicUsize::new(0));
        let woken_clone = Arc::clone(&woken);
        let cache = ImageCacheManager::new(
            64,
            2,
            1,
            Arc::new(move |_| {
                woken_clone.fetch_add(1, Ordering::Relaxed);
            }),
        );

        let _ = cache.request_and_prefetch(&container, 1);

        // Wait up to 2s for index 1 and its neighbors (0, 2, 3) to finish decoding
        for _ in 0..40 {
            if woken.load(Ordering::Relaxed) >= 4 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        assert!(matches!(cache.get(0), CacheLookup::Hit(_)));
        assert!(matches!(cache.get(1), CacheLookup::Hit(_)));
        assert!(matches!(cache.get(2), CacheLookup::Hit(_)));
        assert!(matches!(cache.get(3), CacheLookup::Hit(_)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_byte_accounting_matches_retained_entries_after_capacity_eviction() {
        let mut inner = CacheInner::new(512 * 1024 * 1024);
        let active_key = CacheKey {
            generation: 1,
            index: 299,
        };

        // Insert 300 entries (exceeding the 256-entry LruCache capacity cap)
        for i in 0..300 {
            let img = Arc::new(DecodedImage {
                width: 16,
                height: 16,
                rgba: vec![0u8; 16 * 16 * 4],
                orientation: hv_core::ExifOrientation::Normal,
                format_name: "PNG",
                file_size: 1024,
                decode_ms: 0.1,
                exif: hv_core::ExifSummary::default(),
                ai_info: None,
                color_profile_name: None,
                frame0_delay_ms: 0,
                extra_frames: Vec::new(),
            });
            inner.insert(
                CacheKey {
                    generation: 1,
                    index: i,
                },
                img,
                active_key,
            );
        }

        assert_eq!(inner.lru.len(), 256);
        let actual_sum: usize = inner.lru.iter().map(|(_, v)| v.byte_size()).sum();
        assert_eq!(inner.current_bytes, actual_sum);
    }
}
