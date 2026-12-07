//! Tile mappings whose spans can go in one `UpdateTileMappings` call (`LARP_TILE_SPAN_MERGE`).
//!
//! `crate::sparse` sends one call per reserved buffer and heap, with as many regions
//! and ranges in it as that buffer has chunks this submission touches (`sparse::update`).
//! Chunks taken from one heap are often neighbours, and the chunks of a buffer that are
//! mapped together are often contiguous. When they are, the regions can be joined: a
//! run of contiguous tiles of the buffer, mapped from a run of contiguous tiles of the
//! heap, is one region and one range instead of one pair per chunk.
//! heap, is one region and one range instead of one pair per chunk.
//!
//! That matters most under Wine: vkd3d-proton turns each range into a sparse-memory bind,
//! and NVIDIA's driver registers a DMA mapping for each bound range. The wall some titles
//! hit there (`intermapRegisterDmaMapping: Failed to insert new mapping node`, which takes
//! the whole PC down, and is why `LARP_WINE_NO_SPARSE` is on under Wine by default) is the
//! number of insertions, not the bytes. Joining runs lowers that number for the same
//! mapped bytes.
//!
//! Only mappings that are provably the same mapping are joined: the same buffer and heap,
//! contiguous tile coordinates, contiguous heap offsets, and none of the pieces overlapping.
//! A mapping to NULL joins only with other NULL mappings of the same buffer. Anything the
//! rules do not prove stays as it is today, one region a chunk. A run the rules make is
//! contiguous in the buffer and, for a heap mapping, in the heap, so its tiles and its heap
//! ranges are disjoint by construction; [`overlaps`] says so of a batch, and the diagnostics
//! build checks it there rather than in every submission.
//!
//! Unset leaves today's shape, one region a chunk; `1`, `on`, `true` or `yes` turns the
//! joining on. The joined shape is new for the drivers, so it starts off and is turned on by
//! whoever measures it.

use std::sync::atomic::{AtomicU64, Ordering};

/// One mapping to send: of one buffer and heap (`key`), `tiles` of them from tile `tile`,
/// from the heap's tiles at `offset` (`0` when it is mapped to NULL).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Item {
    /// The buffer and heap this mapping binds, already ordered so equal keys are adjacent.
    pub key: (usize, usize),
    /// The first tile of the buffer the region starts at.
    pub tile: u32,
    /// How many tiles the region covers.
    pub tiles: u32,
    /// The first tile of the heap the range starts at; `0` for a mapping to NULL.
    pub offset: u32,
    /// Whether this mapping binds to NULL rather than to the heap.
    pub null: bool,
}

/// The most pieces one joined run may hold. Past it the run is sent as it is, so a buffer
/// with a great many chunks never builds an oversized array.
pub(crate) const LIMIT: usize = 32;

/// The runs of `items` to send as one region each: `(start, len)` indices into `items`, in
/// order. A run joins while the next item is of the same buffer and heap, starts where the
/// run ends in the buffer, and - for a mapping to the heap - starts where it ends in the
/// heap. A mapping to NULL has no heap offset to be contiguous with, so NULL mappings of
/// one buffer join on their tile coordinates alone. A zero-sized mapping joins nothing.
///
/// Pure: unit-tested with no Windows objects, no card and no title memory.
pub(crate) fn runs(items: &[Item], limit: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let head = items[i];
        let mut tiles = head.tiles;
        let mut len = 1;
        while i + len < items.len()
            && len < limit
            && items[i + len].key == head.key
            && items[i + len].null == head.null
            && head.tiles > 0
            && items[i + len].tiles > 0
            // Contiguous in the buffer: the next piece starts where the run ends there.
            && items[i + len].tile == head.tile + tiles
        {
            // For a heap mapping it must be contiguous in the heap too: an overlapping or
            // distant piece is not the same mapping. A mapping to NULL names no heap offset,
            // so NULL mappings of one buffer join on their tile coordinates alone.
            if head.null || items[i + len].offset == head.offset + tiles {
                tiles += items[i + len].tiles;
                len += 1;
            } else {
                break;
            }
        }
        out.push((i, len));
        i += len;
    }
    out
}

/// Whether `a` and `b` bind the same tiles twice: two ranges of a heap whose tiles overlap,
/// or two regions of a buffer whose tiles overlap. `runs` never makes an overlapping run, and
/// this says so of a whole batch a call would send. Only the diagnostics build checks batches
/// (see `sparse::update`), so it is not compiled away in the others.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn overlaps(items: &[Item]) -> bool {
    for (i, a) in items.iter().enumerate() {
        for b in &items[i + 1..] {
            if a.key != b.key || a.null != b.null {
                continue;
            }
            let tiles_cross = |at: u32, tiles: u32, other_at: u32, other_tiles: u32| {
                tiles > 0 && other_tiles > 0 && at < other_at + other_tiles && other_at < at + tiles
            };
            if tiles_cross(a.tile, a.tiles, b.tile, b.tiles)
                || (!a.null && tiles_cross(a.offset, a.tiles, b.offset, b.tiles))
            {
                return true;
            }
        }
    }
    false
}

/// Regions joined and runs made since the process began.
static JOINED: AtomicU64 = AtomicU64::new(0);
static RUNS: AtomicU64 = AtomicU64::new(0);

/// Whether the value turns the joining on. Trimmed first: a value set from a `.cmd` file
/// keeps its spaces, and it must still turn the joining over.
fn parse(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("1")
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// Whether the joining is on. Read once; off unless `LARP_TILE_SPAN_MERGE` names it, because
/// the shape a joined call takes is new for the drivers and no run here measured it.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse(std::env::var("LARP_TILE_SPAN_MERGE").ok().as_deref());
        if on {
            tracing::info!(
                "sparse: LARP_TILE_SPAN_MERGE=1, contiguous tile mappings joined into one region"
            );
        }
        on
    })
}

/// Notes one run made of `pieces` mappings, and says once that the joining is happening.
pub(crate) fn note(pieces: usize) {
    JOINED.fetch_add(pieces as u64, Ordering::Relaxed);
    if RUNS.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(
            pieces,
            joined = JOINED.load(Ordering::Relaxed),
            "sparse: contiguous tile mappings joined into one region (LARP_TILE_SPAN_MERGE)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, LIMIT, overlaps, parse, runs};

    #[test]
    fn only_an_explicit_value_turns_the_joining_on() {
        for v in ["1", "on", "ON", "true", "yes", " 1 ", "1\t"] {
            assert!(parse(Some(v)), "{v:?} should turn the joining on");
        }
        for v in ["", "0", "off", "OFF", "maybe"] {
            assert!(!parse(Some(v)), "{v:?} should leave one region a chunk");
        }
        assert!(!parse(None));
    }

    /// A mapping of buffer 7 heap 1 (`key` is the buffer and heap the call binds).
    fn heap(tile: u32, tiles: u32, offset: u32) -> Item {
        Item {
            key: (7, 1),
            tile,
            tiles,
            offset,
            null: false,
        }
    }

    fn null(tile: u32, tiles: u32) -> Item {
        Item {
            key: (7, 0),
            tile,
            tiles,
            offset: 0,
            null: true,
        }
    }

    fn other(tile: u32, tiles: u32, offset: u32) -> Item {
        Item {
            key: (8, 1),
            tile,
            tiles,
            offset,
            null: false,
        }
    }

    #[test]
    fn contiguous_pieces_of_one_buffer_and_heap_join() {
        let items = [heap(0, 4, 100), heap(4, 4, 104), heap(8, 4, 108)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 3)]);
    }

    #[test]
    fn a_gap_in_the_heap_stays_two_regions() {
        // The pieces come from a heap's free list: neighbours in the buffer need not be
        // neighbours in the heap, and only contiguous heap tiles are one range.
        let items = [heap(0, 4, 100), heap(4, 4, 400)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn a_gap_in_the_buffer_stays_two_regions() {
        let items = [heap(0, 4, 100), heap(8, 4, 104)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn another_buffer_or_heap_never_joins() {
        let items = [heap(0, 4, 100), other(4, 4, 104)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn mappings_to_null_join_on_their_tiles_alone() {
        // NULL mappings name no heap offset; their regions join on contiguous tiles.
        let items = [null(0, 4), null(4, 4)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 2)]);
        // And never with a heap mapping of the same buffer.
        let mixed = [null(0, 4), heap(4, 4, 100)];
        assert_eq!(runs(&mixed, LIMIT), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn a_run_stops_at_its_limit_and_the_next_run_goes_on() {
        let items: Vec<Item> = (0..70).map(|i| heap(i * 4, 4, 100 + i * 4)).collect();
        let plan = runs(&items, LIMIT);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0], (0, LIMIT));
        assert_eq!(plan[1], (LIMIT, LIMIT));
        assert_eq!(plan[2], (2 * LIMIT, 70 - 2 * LIMIT));
    }

    #[test]
    fn an_empty_batch_makes_no_runs() {
        assert!(runs(&[], LIMIT).is_empty());
    }

    #[test]
    fn a_zero_sized_mapping_joins_nothing() {
        let items = [heap(0, 0, 100), heap(0, 4, 100)];
        assert_eq!(runs(&items, LIMIT), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn a_batch_that_crosses_itself_is_said_to_overlap() {
        // One call binds one buffer and one heap: two ranges of that heap crossing, or two
        // regions of that buffer crossing, is a shape no call may send.
        let crossed_heap = [heap(0, 4, 100), heap(4, 4, 102)];
        assert!(overlaps(&crossed_heap));
        let crossed_tiles = [heap(0, 4, 100), heap(2, 4, 200)];
        assert!(overlaps(&crossed_tiles));
        // Of another buffer: not one call's batch, so not an overlap.
        assert!(!overlaps(&[heap(0, 4, 100), other(4, 4, 102)]));
    }

    #[test]
    fn overlapping_runs_are_never_produced_by_the_joining() {
        // Whatever runs the joining makes, its tiles and heap ranges are disjoint: the
        // invariant the NVIDIA driver's mapping tree needs (module comment).
        let items = [
            heap(0, 4, 100),
            heap(4, 4, 104),
            heap(8, 4, 300),
            heap(12, 4, 304),
        ];
        assert!(!overlaps(&items));
        for (start, len) in runs(&items, LIMIT) {
            assert!(
                !overlaps(&items[start..start + len]),
                "run {start}+{len} overlaps"
            );
        }
    }
}
