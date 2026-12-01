//! CellImageCache — the rendered cell images, with CLOCK eviction.
//!
//! `TextRenderer` paints a cell by copying an image of it: the glyph
//! blended between its two colors, packed in the framebuffer's pixel format
//! (`text_renderer.rs`, module comment). Rendering one costs a glyph
//! rasterization and a blend per pixel; copying one costs `line_height` row
//! copies. So images are kept, keyed by what they are drawn from, and only
//! a new (character, bold, foreground, background) is ever rendered.
//!
//! # Size
//!
//! The cache holds `capacity` images, chosen from the screen
//! (`capacity_for_screen`): two screens of cells, so a screen where every
//! cell is different still fits, together with the screen before it. A
//! memory budget caps it on a very large grid or a deep pixel format.
//!
//! # Eviction: CLOCK
//!
//! When the cache is full, a new image takes the slot of one that has not
//! been used recently. CLOCK (Corbató, 1968; the second-chance algorithm
//! of Tanenbaum, *Modern Operating Systems*, §3.4.5) approximates "least
//! recently used" without keeping the slots in use order:
//!
//! ```text
//!   slots:   [ a* ][ b  ][ c* ][ d* ]        * = referenced since the hand
//!                    ^ hand                      last passed
//!   insert e: the hand stops at the first slot without *, clearing the *
//!             of each slot it passes; b is replaced, the hand moves on.
//!   slots:   [ a* ][ e  ][ c* ][ d* ]
//!                          ^ hand
//! ```
//!
//! Every hit sets the slot's `referenced` bit; the hand clears it when it
//! passes. An image in use on screen is looked up on every repaint of its
//! cells, so it keeps its bit and survives; an image nothing has painted
//! since the last sweep goes first. A hit costs a map lookup and a store;
//! a miss sweeps at most once around the slots.
//!
//! This file is pure (no system calls), so the host tests in
//! `bzdisplayd-tests` include it directly.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Screens of distinct cells the cache holds (see "Size").
pub const SCREENS_CACHED: usize = 2;

/// The most bytes of images kept, whatever the screen (see "Size"): at
/// 32 bits per pixel and 8 × 16-pixel cells an image is 512 bytes, so
/// 8 MiB is 16384 images, two screens of a 128 × 64 grid.
pub const CACHE_BYTE_BUDGET: usize = 8 * 1024 * 1024;

/// How many images to keep for a grid of `rows × columns` cells whose
/// images are `image_bytes` long each: `SCREENS_CACHED` screens, at most
/// `CACHE_BYTE_BUDGET` bytes, and never less than one screen plus one, so
/// a screen being painted never evicts its own cells.
pub fn capacity_for_screen(rows: usize, columns: usize, image_bytes: usize) -> usize {
    let cells = rows * columns;
    let budget = CACHE_BYTE_BUDGET / image_bytes.max(1);
    (SCREENS_CACHED * cells).min(budget).max(cells + 1)
}

struct Slot<K, V> {
    key: K,
    value: V,
    /// Used since the hand last passed (see "Eviction: CLOCK").
    referenced: bool,
}

pub struct CellImageCache<K, V> {
    /// Where each cached key lives in `slots`.
    index: BTreeMap<K, usize>,
    /// The images; grows up to `capacity`, then slots are reused.
    slots: Vec<Slot<K, V>>,
    capacity: usize,
    /// The next slot the hand looks at when an image must go.
    hand: usize,
}

impl<K: Ord + Copy, V> CellImageCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        CellImageCache { index: BTreeMap::new(), slots: Vec::new(), capacity: capacity.max(1), hand: 0 }
    }

    /// The value of `key`, marked as used; `None` on a miss.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let slot = &mut self.slots[*self.index.get(key)?];
        slot.referenced = true;
        Some(&slot.value)
    }

    /// The value of `key` without marking it used.
    pub fn peek(&self, key: &K) -> Option<&V> {
        Some(&self.slots[*self.index.get(key)?].value)
    }

    /// Add `key` (not cached yet), evicting one entry by CLOCK when full.
    /// A new entry starts unreferenced: it survives the next sweep only if
    /// it is used again before the hand comes back to it.
    pub fn insert(&mut self, key: K, value: V) {
        if self.slots.len() < self.capacity {
            self.index.insert(key, self.slots.len());
            self.slots.push(Slot { key, value, referenced: false });
            return;
        }
        // Give each referenced slot a second chance; after one full turn
        // every bit is clear, so the loop stops within two turns.
        while self.slots[self.hand].referenced {
            self.slots[self.hand].referenced = false;
            self.hand = (self.hand + 1) % self.capacity;
        }
        let victim = &mut self.slots[self.hand];
        self.index.remove(&victim.key);
        self.index.insert(key, self.hand);
        *victim = Slot { key, value, referenced: false };
        self.hand = (self.hand + 1) % self.capacity;
    }
}
