//! The title's views of its physical pages, as the runtime maps them
//! (`larp_hle` xmem: each allocation of physical pages a section, each
//! mapping a view of consecutive pages of it): which title memory views
//! show now ([`shown`], what makes it readable in place), and which other
//! addresses show the same bytes ([`aliases_of_block`], for the write
//! guards).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// By section bytes, one 64 KiB block at a time (section, offset): the
    /// addresses of the views' blocks that show them. The title maps the
    /// same physical pages at more than one address (Bink's video planes:
    /// once for the GPU, once 0x600000000 lower for its decoder), and the
    /// write guards must guard every address a block shows at
    /// ([`aliases_of_block`]).
    by_bytes: BTreeMap<(usize, u64), BTreeSet<usize>>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views { views: BTreeMap::new(), by_bytes: BTreeMap::new() });

/// The unit of [`Views::by_bytes`]: the write guards' block.
const ALIAS_BLOCK: usize = 64 << 10;

impl Views {
    /// Adds (or, with `add` false, removes) the blocks of the view at `at`
    /// to [`Views::by_bytes`]. Views not aligned to blocks are left out.
    fn index(&mut self, at: usize, (len, section, offset): (usize, usize, u64), add: bool) {
        if at % ALIAS_BLOCK != 0 || offset % ALIAS_BLOCK as u64 != 0 {
            return;
        }
        for i in 0..len / ALIAS_BLOCK {
            let key = (section, offset + (i * ALIAS_BLOCK) as u64);
            let address = at + i * ALIAS_BLOCK;
            if add {
                self.by_bytes.entry(key).or_default().insert(address);
            } else if let Some(set) = self.by_bytes.get_mut(&key) {
                set.remove(&address);
                if set.is_empty() {
                    self.by_bytes.remove(&key);
                }
            }
        }
    }
}

/// The other addresses (block starts) whose views show the same section
/// bytes as the block at `block` (a block start), if a view holds it;
/// `None` if there are `crate::watch::MANY_VIEWS` or more. They are not
/// listed then: the title shows one page wherever it has nothing, at
/// thousands of addresses, and each view of it mapped asked for them
/// (`crate::watch::views_mapped`), a list as long as the views so far for
/// every view.
pub(crate) fn aliases_of_block(block: usize) -> Option<Vec<usize>> {
    let v = views();
    let Some((&base, &(_, section, offset))) = v.views.range(..=block).next_back().filter(|(b, w)| **b + w.0 > block)
    else {
        return Some(Vec::new());
    };
    let key = (section, offset + (block - base) as u64);
    let Some(set) = v.by_bytes.get(&key) else {
        return Some(Vec::new());
    };
    let others = set.len() - usize::from(set.contains(&block));
    (others < crate::watch::MANY_VIEWS).then(|| set.iter().copied().filter(|&a| a != block).collect())
}

fn views() -> std::sync::MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    {
        let mut v = views();
        if let Some(old) = v.views.insert(at, (len, section, offset)) {
            v.index(at, old, false);
        }
        v.index(at, (len, section, offset), true);
    }
    // Writable from now on: guarded blocks at other addresses of these
    // bytes are noted written (`crate::watch`; not under our lock, which
    // the guards take after their own).
    crate::watch::views_mapped(at, len);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(at: usize, len: usize) {
    let mut v = views();
    if v.views.is_empty() {
        return;
    }
    let end = at.saturating_add(len);
    let first = v.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at).map(|(base, _)| *base);
    let gone: Vec<usize> = first.into_iter().chain(v.views.range(at.saturating_add(1)..end).map(|(base, _)| *base)).collect();
    for base in gone {
        if let Some(view) = v.views.remove(&base) {
            v.index(base, view, false);
        }
    }
}

/// Whether views the runtime mapped show every byte of `[at, at + len)`
/// now (`crate::safecopy::read`: what makes a step's source readable
/// in place). Holds only while the caller excludes changes of the mapping
/// over the range (`crate::watch::title_memory_reading_now`).
pub(crate) fn shown(at: usize, len: usize) -> bool {
    let v = views();
    let end = at + len.max(1);
    let Some((&base, &(bytes, ..))) = v.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at) else {
        return false;
    };
    let mut reached = base + bytes;
    while reached < end {
        let Some(&(bytes, ..)) = v.views.get(&reached) else {
            return false;
        };
        reached += bytes;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Maps `[at, at + len)` as a view of `section` from `offset`, as
    /// [`title_memory_view`] does, without telling the write guards.
    fn map(at: usize, len: usize, section: usize, offset: u64) {
        let mut v = views();
        if let Some(old) = v.views.insert(at, (len, section, offset)) {
            v.index(at, old, false);
        }
        v.index(at, (len, section, offset), true);
    }

    #[test]
    fn a_block_shown_at_a_few_addresses_lists_the_others() {
        let (section, base) = (0x5ec7_0001, 0x7100_0000_0000);
        for i in 0..3 {
            map(base + i * 0x100_0000, ALIAS_BLOCK, section, 0);
        }
        let mut others = aliases_of_block(base).unwrap();
        others.sort_unstable();
        assert_eq!(others, [base + 0x100_0000, base + 0x200_0000]);
    }

    #[test]
    fn a_block_shown_at_many_addresses_lists_none() {
        let (section, base) = (0x5ec7_0002, 0x7200_0000_0000);
        let many = crate::watch::MANY_VIEWS;
        for i in 0..many {
            map(base + i * ALIAS_BLOCK, ALIAS_BLOCK, section, 0);
        }
        // One less than the bound of other views: still listed.
        assert_eq!(aliases_of_block(base).map(|a| a.len()), Some(many - 1));
        map(base + many * ALIAS_BLOCK, ALIAS_BLOCK, section, 0);
        assert_eq!(aliases_of_block(base), None);
        assert_eq!(aliases_of_block(base + many * ALIAS_BLOCK), None);
    }

    #[test]
    fn a_block_no_view_holds_has_no_others() {
        assert_eq!(aliases_of_block(0x7300_0000_0000), Some(Vec::new()));
    }
}
