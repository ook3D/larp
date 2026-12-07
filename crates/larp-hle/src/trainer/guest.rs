//! The trainer's way into the title: its code runs natively in our process
//! (`larp_loader`), so a title function is called as any function is, by
//! its address, and its memory is ours to read. What this adds is care:
//! every read and write is checked against the pages' state first
//! (committed, readable or writable, no guard page), a pointer chain stops
//! at the first bad link, and a call takes its arguments as the Windows x64
//! convention places them whatever their types.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};

/// Where the title's image is mapped; 0 before `set_base`.
static BASE: AtomicUsize = AtomicUsize::new(0);

pub fn set_base(base: usize) {
    BASE.store(base, Ordering::Release);
}

/// The title's image base (0 before the trainer was installed).
pub fn base() -> usize {
    BASE.load(Ordering::Acquire)
}

/// The address of `rva` in the title's image.
pub fn at(rva: usize) -> usize {
    base() + rva
}

/// Whether `len` bytes from `addr` are committed and allow `write` (or
/// reading only), page by page.
fn pages_allow(addr: usize, len: usize, write: bool) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut at = addr;
    while at < end {
        let mut info = MEMORY_BASIC_INFORMATION {
            BaseAddress: std::ptr::null_mut(),
            AllocationBase: std::ptr::null_mut(),
            AllocationProtect: 0,
            PartitionId: 0,
            RegionSize: 0,
            State: 0,
            Protect: 0,
            Type: 0,
        };
        // SAFETY: a plain query into a local.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 || info.State != MEM_COMMIT || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0 {
            return false;
        }
        let protect = info.Protect & 0xFF;
        let ok = if write {
            matches!(protect, PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
        } else {
            matches!(
                protect,
                PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
            )
        };
        if !ok {
            return false;
        }
        let region_end = info.BaseAddress as usize + info.RegionSize;
        if region_end <= at {
            return false;
        }
        at = region_end;
    }
    true
}

/// `len` bytes at `addr`, if they can be read.
pub fn read_bytes(addr: usize, len: usize) -> Option<Vec<u8>> {
    if !pages_allow(addr, len, false) {
        return None;
    }
    let mut out = vec![0u8; len];
    // SAFETY: the pages are committed and readable (checked just above;
    // the title does not free its static data or its live objects' pages
    // under a running frame).
    unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), len) };
    Some(out)
}

/// The `T` at `addr`, if it can be read.
pub fn read<T: Copy>(addr: usize) -> Option<T> {
    if !pages_allow(addr, size_of::<T>(), false) {
        return None;
    }
    // SAFETY: as in `read_bytes`; unaligned allowed.
    Some(unsafe { (addr as *const T).read_unaligned() })
}

/// Writes `bytes` at `addr` if the pages there are writable; false if not.
pub fn write_bytes(addr: usize, bytes: &[u8]) -> bool {
    if !pages_allow(addr, bytes.len(), true) {
        return false;
    }
    // SAFETY: committed, writable pages (checked just above).
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len()) };
    true
}

/// A pointer chain as Cheat Engine walks one: from `start`, every offset
/// but the last is added and the pointer there read; the last is added to
/// what that leaves. No offsets: `start` itself. `None` at a link that
/// cannot be read or is null.
pub fn walk(start: usize, offsets: &[i64]) -> Option<usize> {
    let Some((&last, links)) = offsets.split_last() else {
        return (start != 0).then_some(start);
    };
    let mut p = start;
    for &o in links {
        p = read::<usize>(p.wrapping_add_signed(o as isize))?;
        if p == 0 {
            return None;
        }
    }
    Some(p.wrapping_add_signed(last as isize))
}

/// The most arguments [`call`] passes.
pub const MAX_ARGS: usize = 12;

/// Calls the function at `addr` with `args`, each an argument's 64 bits
/// (a float's in its low bits), placed as the Windows x64 convention does:
/// the first four in both their integer register (rcx, rdx, r8, r9) and
/// their vector register (xmm0 to xmm3), so a callee finds each wherever
/// its type puts it; the rest on the stack above the 32 bytes of home
/// space. Returns rax and the low 64 bits of xmm0.
///
/// # Safety
/// `addr` is a function of the title that takes these arguments, called
/// on a thread on which it may run (inside a script's run of the VM, for script
/// commands: `super::vm_entering`), with every pointer argument valid for it.
pub unsafe fn call(addr: usize, args: &[u64]) -> (u64, u64) {
    assert!(args.len() <= MAX_ARGS, "a trainer call takes at most {MAX_ARGS} arguments");
    let mut slots = [0u64; MAX_ARGS];
    slots[..args.len()].copy_from_slice(args);
    let rax: u64;
    let xmm0: f64;
    // SAFETY: the caller's contract. On entry to the block the stack is
    // aligned for a call; 0x60 (home space and eight stack arguments) keeps
    // it so. Every register the convention lets the callee change is
    // declared clobbered.
    unsafe {
        std::arch::asm!(
            "sub rsp, 0x60",
            "mov rax, [r10 + 0x20]",
            "mov [rsp + 0x20], rax",
            "mov rax, [r10 + 0x28]",
            "mov [rsp + 0x28], rax",
            "mov rax, [r10 + 0x30]",
            "mov [rsp + 0x30], rax",
            "mov rax, [r10 + 0x38]",
            "mov [rsp + 0x38], rax",
            "mov rax, [r10 + 0x40]",
            "mov [rsp + 0x40], rax",
            "mov rax, [r10 + 0x48]",
            "mov [rsp + 0x48], rax",
            "mov rax, [r10 + 0x50]",
            "mov [rsp + 0x50], rax",
            "mov rax, [r10 + 0x58]",
            "mov [rsp + 0x58], rax",
            "mov rcx, [r10]",
            "mov rdx, [r10 + 0x08]",
            "mov r8, [r10 + 0x10]",
            "mov r9, [r10 + 0x18]",
            "movq xmm0, rcx",
            "movq xmm1, rdx",
            "movq xmm2, r8",
            "movq xmm3, r9",
            "call r11",
            "add rsp, 0x60",
            in("r10") slots.as_ptr(),
            in("r11") addr,
            lateout("rax") rax,
            lateout("xmm0") xmm0,
            clobber_abi("win64"),
        );
    }
    (rax, xmm0.to_bits())
}

/// Strings handed to the title, kept alive for the next [`KEPT`] made
/// after them: long past the call they were made for, which reads them on
/// the same thread before it returns.
const KEPT: usize = 32;
static STRINGS: Mutex<Vec<Box<[u8]>>> = Mutex::new(Vec::new());

/// A NUL-terminated copy of `text` the title can read, and its address.
pub fn string(text: &str) -> usize {
    let mut bytes = Vec::with_capacity(text.len() + 1);
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(0);
    let bytes = bytes.into_boxed_slice();
    let addr = bytes.as_ptr() as usize;
    let mut kept = STRINGS.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() == KEPT {
        kept.remove(0);
    }
    kept.push(bytes);
    addr
}

/// RAGE's name hash (Jenkins one-at-a-time over the lower-cased bytes).
pub fn joaat(text: &str) -> u32 {
    let mut h: u32 = 0;
    for b in text.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The title's 64-bit name hash (models, archetypes): the low half of
/// MurmurHash3 x64-128, seed 0, over the lower-cased bytes.
pub fn murmur64(text: &str) -> u64 {
    const C1: u64 = 0x87C3_7B91_1142_53D5;
    const C2: u64 = 0x4CF5_AD43_2745_937F;
    fn fmix(mut k: u64) -> u64 {
        k ^= k >> 33;
        k = k.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        k ^= k >> 33;
        k = k.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        k ^ (k >> 33)
    }
    let data: Vec<u8> = text.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let (mut h1, mut h2) = (0u64, 0u64);
    let blocks = data.chunks_exact(16);
    let tail = blocks.remainder();
    for b in blocks {
        let k1 = u64::from_le_bytes(b[..8].try_into().unwrap_or_default());
        let k2 = u64::from_le_bytes(b[8..].try_into().unwrap_or_default());
        h1 ^= k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52DC_E729);
        h2 ^= k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5AB5);
    }
    let word = |bytes: &[u8]| {
        let mut w = [0u8; 8];
        w[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(w)
    };
    if tail.len() > 8 {
        h2 ^= word(&tail[8..]).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= word(&tail[..tail.len().min(8)]).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    let len = data.len() as u64;
    h1 ^= len;
    h2 ^= len;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix(h1);
    h2 = fmix(h2);
    h1.wrapping_add(h2)
}

#[cfg(test)]
mod tests {
    use super::{call, joaat, murmur64, read, walk, write_bytes};

    extern "win64" fn mixed(a: i32, b: f32, c: u64, d: f64, e: u64, f: f32, g: i64) -> f64 {
        f64::from(a) + f64::from(b) + c as f64 + d + e as f64 + f64::from(f) + g as f64
    }

    extern "win64" fn many(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64, i: u64, j: u64, k: u64, l: u64) -> u64 {
        a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j + 11 * k + 12 * l
    }

    #[test]
    fn calls_place_integers_floats_and_stack_arguments() {
        let args = [
            (-3i64) as u64,
            u64::from(1.5f32.to_bits()),
            10,
            0.25f64.to_bits(),
            100,
            u64::from(2.0f32.to_bits()),
            1000,
        ];
        // SAFETY: a function of ours with this signature.
        let (_, xmm0) = unsafe { call(mixed as *const () as usize, &args) };
        assert_eq!(f64::from_bits(xmm0), -3.0 + 1.5 + 10.0 + 0.25 + 100.0 + 2.0 + 1000.0);
        let ones = [1u64; 12];
        // SAFETY: as above.
        let (rax, _) = unsafe { call(many as *const () as usize, &ones) };
        assert_eq!(rax, (1..=12).sum::<u64>());
    }

    #[test]
    fn reads_writes_and_chains_refuse_bad_memory() {
        let mut target = 0x1122_3344u32;
        let holder: [usize; 2] = [0, &mut target as *mut u32 as usize - 8];
        let p = walk(holder.as_ptr() as usize, &[8, 8]).unwrap();
        assert_eq!(read::<u32>(p), Some(0x1122_3344));
        assert!(write_bytes(p, &7u32.to_le_bytes()));
        assert_eq!(target, 7);
        assert_eq!(walk(holder.as_ptr() as usize, &[0, 8]), None, "a null link stops the walk");
        assert_eq!(read::<u32>(16), None);
        assert!(!write_bytes(16, &[0]));
        let code = joaat as *const () as usize;
        assert!(!write_bytes(code, &[0xCC]), "code pages are not written");
    }

    #[test]
    fn joaat_matches_known_hashes() {
        assert_eq!(joaat("adder"), 0xB779_A091);
        assert_eq!(joaat("ADDER"), 0xB779_A091);
    }

    #[test]
    fn murmur64_matches_the_titles_model_hashes() {
        assert_eq!(murmur64("sanchez"), 0x10D3_23D5_55AC_74DB);
        assert_eq!(murmur64("Comet"), 0xC39F_87F8_ECBD_A3FB);
        assert_eq!(murmur64("annihilator"), 0x1D27_91CE_E56C_976B);
    }
}
