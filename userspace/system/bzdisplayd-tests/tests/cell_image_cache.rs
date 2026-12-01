// bzdisplayd-tests/tests/cell_image_cache.rs — the cell image cache, its
// size and its CLOCK eviction (bzdisplayd/src/cell_image_cache.rs).

extern crate alloc;

#[path = "../../bzdisplayd/src/cell_image_cache.rs"]
mod cell_image_cache;

use cell_image_cache::*;

/// Look `key` up the way `TextRenderer::paint_cell` does: render (here,
/// count a miss) and insert when it is not cached. Returns true on a hit.
fn paint(cache: &mut CellImageCache<u32, u32>, key: u32) -> bool {
    if cache.get(&key).is_some() {
        return true;
    }
    cache.insert(key, key * 10);
    false
}

/// Hits out of `frames` repaints of `keys`, after one frame to warm up.
fn hit_rate(cache: &mut CellImageCache<u32, u32>, frames: usize, frame: impl Fn(usize) -> Vec<u32>) -> f64 {
    for key in frame(0) {
        paint(cache, key);
    }
    let (mut hits, mut lookups) = (0, 0);
    for number in 1..=frames {
        for key in frame(number) {
            hits += paint(cache, key) as usize;
            lookups += 1;
        }
    }
    hits as f64 / lookups as f64
}

#[test]
fn capacity_is_two_screens_within_the_budget() {
    assert_eq!(capacity_for_screen(48, 128, 512), 2 * 48 * 128);
    // A deep format on a big grid: the byte budget wins...
    assert_eq!(capacity_for_screen(48, 100, 1024), CACHE_BYTE_BUDGET / 1024);
    // ...but never below one screen and one more image.
    assert_eq!(capacity_for_screen(128, 256, 1 << 20), 128 * 256 + 1);
}

#[test]
fn hit_returns_the_value_and_miss_none() {
    let mut cache = CellImageCache::new(4);
    cache.insert(7u32, 70u32);
    assert_eq!(cache.get(&7), Some(&70));
    assert_eq!(cache.get(&8), None);
}

#[test]
fn full_cache_evicts_one_unused_entry_not_all() {
    let mut cache = CellImageCache::new(4);
    for key in 1..=4u32 {
        cache.insert(key, key);
    }
    // 1, 3 and 4 are used again; 2 is not, so it is the one to go.
    for key in [1, 3, 4] {
        assert!(cache.get(&key).is_some());
    }
    cache.insert(5, 5);
    assert_eq!(cache.peek(&2), None);
    for key in [1, 3, 4, 5] {
        assert_eq!(cache.peek(&key), Some(&key), "key {key} was evicted");
    }
}

#[test]
fn every_entry_used_still_makes_room() {
    // All referenced: the hand clears every bit once and takes the slot
    // it started at, in finite time.
    let mut cache = CellImageCache::new(3);
    for key in 1..=3u32 {
        cache.insert(key, key);
        cache.get(&key);
    }
    cache.insert(4, 4);
    assert_eq!(cache.peek(&4), Some(&4));
    assert_eq!([1, 2, 3].iter().filter(|key| cache.peek(key).is_some()).count(), 2);
}

#[test]
fn working_set_larger_than_a_screen_keeps_hitting() {
    // A 10 × 10 grid caches 200 images. A program cycling through 150
    // different cells (one and a half screens, as true-color art that
    // scrolls) finds them all after the first frame: the size comes from
    // the screen, so a working set of more than one screen fits.
    let mut cache = CellImageCache::new(capacity_for_screen(10, 10, 512));
    let rate = hit_rate(&mut cache, 20, |_| (0..150).collect());
    assert_eq!(rate, 1.0);
}

#[test]
fn hot_cells_survive_a_stream_of_new_ones() {
    // Each frame repaints the 60 cells of a status bar and prompt and adds
    // 30 never seen before (output that scrolls by). The new ones are
    // evicted first; the hot cells stay cached.
    let mut cache = CellImageCache::new(capacity_for_screen(10, 10, 512));
    let frame = |number: usize| {
        let mut keys: Vec<u32> = (0..60).collect();
        keys.extend((0..30).map(|index| 1000 + (number * 30 + index) as u32));
        keys
    };
    let rate = hit_rate(&mut cache, 100, frame);
    // 60 of every 90 lookups are hot: anything below 2/3 lost hot cells.
    assert!(rate >= 60.0 / 90.0, "hit rate {rate}");
    for key in 0..60 {
        assert!(cache.peek(&key).is_some(), "hot key {key} was evicted");
    }
}
