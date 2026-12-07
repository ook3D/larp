//! The trainer: a menu over the game (F4, [`menu`]) whose items change the
//! title while it runs: call its functions and script commands, write its
//! memory. What each item does is data, a spec ([`spec`]) read at the start
//! from `LARP_TRAINER_SPEC`, else `trainer.toml` beside `larp.exe`, else
//! the compiled-in `trainer/default.toml`.
//!
//! The title's functions are called inside its script VM, never on our
//! threads: a script command's handler reads the running script's context
//! (a TLS slot the VM's caller sets, `SCRIPT_CONTEXT`) without checking it,
//! so it is only called where a script would call it. The menu (the input
//! thread) puts what is asked into a queue; the VM's entry thunk is
//! replaced by [`vm_entering`], which, once a frame of play (counted by
//! [`tick`], called from the in-game tick's detour, `apps/larp`
//! `hooks::ingame_ticking`) and in one script that keeps running, runs the
//! queue, then what every toggle that is on holds (god mode, a frozen
//! clock), then reads what the menu's readouts show, and then enters the
//! VM as the thunk did. Nothing runs before both are placed, nor outside
//! play (the loading screen does not tick).
//!
//! An item whose code is not what its spec expects (the bytes at every
//! function it calls, `spec::Verify`), or that comes from a spec for
//! another build, is shown greyed out and never runs. Only the build the
//! spec's addresses were read from has the trainer at all
//! (`LARP_TRAINER=0` turns it off there too).

mod guest;
mod menu;
mod spec;
mod toml;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

pub use menu::{PAD_BACK, PAD_CONFIRM, PAD_DOWN, PAD_LEFT, PAD_RIGHT, PAD_TOGGLE, PAD_UP, input, is_open};
use spec::{Arg, From, Kind, Op, Place, Root, SourceDef, Spec};

/// The compiled-in spec.
pub(crate) const DEFAULT_SPEC: &str = include_str!("trainer/default.toml");

/// The most argument slots a native is given, and the most it returns.
pub(crate) const ARG_SLOTS: usize = 16;
pub(crate) const RET_SLOTS: usize = 8;

/// BLAKE3 of the one build the default spec's addresses are for (Series X|S 1.0.2.1).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The trainer runs: the build is the one it is for and it was not turned off.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// The in-game tick is detoured: frames of play are counted.
static HOOKED: AtomicBool = AtomicBool::new(false);
/// The script VM's entry is replaced: queued items run there.
static VM_HOOKED: AtomicBool = AtomicBool::new(false);
/// Frames of play [`tick`] has seen.
static TICKS: AtomicU64 = AtomicU64::new(0);

/// The script VM's entry thunk (`jmp` to the VM, then traps), replaced by
/// [`vm_entering`], and the VM it enters, with their bytes in this build.
const VM_THUNK: usize = 0x3DE_2540;
const VM_THUNK_BYTES: [u8; 16] = [0xE9, 0x0B, 0, 0, 0, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC];
const VM: usize = 0x3DE_2550;
const VM_BYTES: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xD8];
/// Where in the thread's TLS block (slot 0) the running script's context
/// is, set by the VM's caller around each entry.
const SCRIPT_CONTEXT: usize = 0x1478;

/// The frame of play ([`TICKS`]) whose run was done; `u64::MAX`: none yet.
static LAST_RUN: AtomicU64 = AtomicU64::new(u64::MAX);
/// The script context the runs are done in, and the frame it was last
/// seen at: kept while that script keeps running.
static SCRIPT: AtomicUsize = AtomicUsize::new(0);
static SCRIPT_SEEN: AtomicU64 = AtomicU64::new(0);
/// The frame of play the readouts were last read at.
static LAST_READ: AtomicU64 = AtomicU64::new(0);

/// The spec as loaded, and whether each of its items may run.
struct Loaded {
    spec: Spec,
    /// Per item: `Err` with why it is greyed out.
    usable: Vec<Result<(), String>>,
    /// Where the spec came from, and a problem to show (a file not read).
    from: String,
    problem: Option<String>,
}

static LOADED: OnceLock<Loaded> = OnceLock::new();

/// Whether the trainer takes F4 (and the input while it is open).
pub fn active() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Where a spec file is looked for: `LARP_TRAINER_SPEC`, else
/// `trainer.toml` beside the executable.
fn spec_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LARP_TRAINER_SPEC").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("trainer.toml"))
}

/// The spec to use: the file's, or the compiled-in one (with what was
/// wrong with the file).
fn load_spec(path: Option<&Path>) -> (Spec, String, Option<String>) {
    let default = || spec::parse(DEFAULT_SPEC).expect("the compiled-in spec parses (a test checks it)");
    let Some(path) = path else {
        return (default(), "compiled-in".to_owned(), None);
    };
    match std::fs::read_to_string(path) {
        Ok(text) => match spec::parse(&text) {
            Ok(s) => (s, path.display().to_string(), None),
            Err(e) => {
                let problem = format!("{} not used: {e}", path.display());
                (default(), "compiled-in".to_owned(), Some(problem))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && std::env::var_os("LARP_TRAINER_SPEC").is_none() => {
            (default(), "compiled-in".to_owned(), None)
        }
        Err(e) => {
            let problem = format!("{} not read ({e}); the compiled-in spec is used", path.display());
            (default(), "compiled-in".to_owned(), Some(problem))
        }
    }
}

/// Whether every byte `checks` names is in the image as named.
fn verified(checks: &[spec::Verify]) -> Result<(), String> {
    for v in checks {
        match guest::read_bytes(guest::at(v.rva), v.bytes.len()) {
            Some(found) if found == v.bytes => {}
            Some(_) => return Err(format!("the code at title+{:#x} is not what the spec expects", v.rva)),
            None => return Err(format!("title+{:#x} cannot be read", v.rva)),
        }
    }
    Ok(())
}

/// The sources an item uses, with the sources those use.
fn sources_used<'a>(s: &'a Spec, a: &spec::Action) -> Vec<&'a spec::Source> {
    fn names_in_place(p: &Place, out: &mut Vec<String>) {
        if let Root::Source(n) = &p.root {
            out.push(n.clone());
        }
    }
    let mut names = Vec::new();
    for op in a.ops.iter().chain(&a.off).chain(&a.hold).chain(&a.on_fail) {
        op.args().into_iter().for_each(|x| x.sources(&mut names));
        if let Op::Write { place, .. } = op {
            names_in_place(place, &mut names);
        }
    }
    if let Kind::Readout { reads, .. } = &a.kind {
        reads.iter().for_each(|x| x.sources(&mut names));
    }
    let mut out: Vec<&spec::Source> = Vec::new();
    while let Some(n) = names.pop() {
        let Some(src) = s.source(&n) else { continue };
        if out.iter().any(|o| o.name == src.name) {
            continue;
        }
        match &src.def {
            SourceDef::Call { args, .. } | SourceDef::Native { args, .. } => {
                args.iter().for_each(|x| x.sources(&mut names));
            }
            SourceDef::Address(p) | SourceDef::Read(p, _) => names_in_place(p, &mut names),
            SourceDef::First(of) => names.extend(of.iter().cloned()),
        }
        out.push(src);
    }
    out
}

/// Sets the trainer up for the image at `base` whose original BLAKE3 is
/// `blake3_hex`: reads its spec and checks every item against the image.
/// Call before the title runs and before any hook changes its code (a
/// check reads the title's own bytes).
pub fn install(blake3_hex: &str, base: usize) {
    if std::env::var("LARP_TRAINER").is_ok_and(|v| v.trim() == "0") {
        println!("trainer        off (LARP_TRAINER=0)");
        return;
    }
    if blake3_hex != RETAIL_BUILD {
        tracing::info!("trainer: none for this build");
        return;
    }
    guest::set_base(base);
    let path = spec_path();
    let (spec, from, problem) = load_spec(path.as_deref());
    let other_build = spec.build.as_deref().filter(|b| !RETAIL_BUILD.starts_with(*b)).map(str::to_owned);
    let usable: Vec<Result<(), String>> = spec
        .actions
        .iter()
        .map(|a| {
            if let Some(b) = &other_build {
                return Err(format!("the spec is for build {b}"));
            }
            verified(&a.verify)?;
            for src in sources_used(&spec, a) {
                verified(&src.verify).map_err(|e| format!("{} ({})", e, src.name))?;
            }
            Ok(())
        })
        .collect();
    for (a, u) in spec.actions.iter().zip(&usable) {
        if let Err(e) = u {
            tracing::warn!("trainer: {} greyed out: {e}", a.id);
        }
    }
    if let Some(p) = &problem {
        println!("trainer        {p}");
    }
    let n = usable.iter().filter(|u| u.is_ok()).count();
    let vm = hook_vm();
    println!(
        "trainer        F4: {} items from the {} spec, {n} usable{}{}",
        spec.actions.len(),
        from,
        if n < spec.actions.len() { " (the rest greyed out, the log says why)" } else { "" },
        match &vm {
            Ok(()) => String::new(),
            Err(e) => format!("; none runs: {e}"),
        }
    );
    let _ = LOADED.set(Loaded { spec, usable, from, problem });
    ENABLED.store(true, Ordering::Release);
}

/// Replaces the script VM's entry thunk with [`vm_entering`], if the thunk
/// and the VM are this build's.
fn hook_vm() -> Result<(), String> {
    verified(&[
        spec::Verify { rva: VM_THUNK, bytes: VM_THUNK_BYTES.to_vec() },
        spec::Verify { rva: VM, bytes: VM_BYTES.to_vec() },
    ])
    .map_err(|e| format!("the script VM's entry: {e}"))?;
    // SAFETY: the thunk's bytes are the ones named (checked just above), a
    // jump the replacement stands in for whole ([`vm_entering`] enters the
    // VM itself); no title code runs yet.
    unsafe { larp_loader::replace(guest::at(VM_THUNK), &VM_THUNK_BYTES, vm_entering as *const () as usize) }
        .map_err(|e| format!("the script VM's entry not replaced: {e}"))?;
    VM_HOOKED.store(true, Ordering::Release);
    tracing::debug!("trainer: the script VM's entry at title+{VM_THUNK:#x} is replaced");
    Ok(())
}

/// The in-game tick is detoured: [`tick`] counts the frames of play.
pub fn game_thread_hooked() {
    HOOKED.store(true, Ordering::Release);
}

/// The running script's context, as the VM's caller set it (0: none).
/// The title reads its TLS block at `[gs:58h][0]`; the loader points those
/// loads at the index the OS gave the image (`title_tls_index`).
fn script_context() -> usize {
    let Some(index) = larp_loader::title_tls_index() else {
        return 0;
    };
    let tls: usize;
    // SAFETY: reads the thread's TLS array pointer from its TEB.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) tls, options(nostack, readonly, preserves_flags)) };
    guest::read::<usize>(tls + 8 * index as usize)
        .filter(|&block| block != 0)
        .and_then(|block| guest::read::<usize>(block + SCRIPT_CONTEXT))
        .unwrap_or(0)
}

/// In place of the script VM's entry thunk: once a frame of play, in a
/// script that keeps running (the first one seen, kept while it runs every
/// frame or so), the trainer's run; then the VM, as the thunk entered it.
extern "win64" fn vm_entering(a: usize, b: usize, c: usize, d: usize) -> usize {
    if ENABLED.load(Ordering::Relaxed) {
        let t = TICKS.load(Ordering::Relaxed);
        if t != 0 && LAST_RUN.load(Ordering::Relaxed) != t {
            let script = script_context();
            if script != 0 {
                let kept = SCRIPT.load(Ordering::Relaxed);
                let seen = SCRIPT_SEEN.load(Ordering::Relaxed);
                if script == kept || kept == 0 || t > seen + 2 {
                    if script != kept {
                        tracing::debug!("trainer: runs in the script whose context is {script:#x} (frame {t})");
                        if kept == 0 {
                            println!("trainer        runs in the game's scripts from frame {t}");
                        }
                    }
                    SCRIPT.store(script, Ordering::Relaxed);
                    SCRIPT_SEEN.store(t, Ordering::Relaxed);
                    LAST_RUN.store(t, Ordering::Relaxed);
                    // A panic must not unwind into the title's script VM.
                    if std::panic::catch_unwind(|| run_frame(t)).is_err() {
                        tracing::error!("trainer: a frame's run panicked; the trainer stops");
                        ENABLED.store(false, Ordering::Release);
                    }
                }
            }
        }
    }
    // SAFETY: the VM's entry (its bytes checked when the thunk was
    // replaced), with the registers the thunk's caller passed.
    let vm: extern "win64" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(guest::at(VM)) };
    vm(a, b, c, d)
}

/// What a run of an item works with: the item's own values.
#[derive(Debug, Clone, Default)]
pub(crate) struct Inputs {
    pub slider: f64,
    /// The picked item's first value, and all of them.
    pub pick: f64,
    pub picks: Vec<f64>,
    pub on: bool,
    pub text: String,
}

/// Which of an item's ops to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    /// Its `ops` (a toggle's `on`).
    Ops,
    /// A toggle's `off`.
    Off,
}

/// A run of an item's ops, which may go on over several frames (`wait`,
/// `require` with `retries`): the op it is at, the frame it goes on at,
/// and what the run has read and kept so far.
struct Job {
    action: usize,
    which: Which,
    inputs: Inputs,
    next: usize,
    wake: u64,
    tries: u32,
    cache: Vec<(String, Vec<u64>)>,
    scratch: Vec<(String, Box<[u64; 8]>)>,
}

/// What came of a run, for the menu's note: the item, and the line.
pub(crate) enum Outcome {
    Done(String),
    Failed(usize, String),
    /// A toggle's hold failed and the toggle was switched off.
    Dropped(usize, String),
}

static QUEUE: Mutex<Vec<Job>> = Mutex::new(Vec::new());
/// The steering held while the menu is closed (`from = "steer"`).
static STEER: Mutex<Steer> = Mutex::new(Steer { forward: 0.0, right: 0.0, up: 0.0, fast: false });
/// Runs waiting for a later frame.
static LATER: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static HOLDS: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static OUTCOMES: Mutex<Vec<Outcome>> = Mutex::new(Vec::new());
/// The readouts' text as last read on the title's thread, by item.
static READOUTS: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
/// A test is running (`LARP_TRAINER_KEYS`).
static TESTING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// The menu is open: readouts are read.
static READING: AtomicBool = AtomicBool::new(false);
/// What `store` ops kept, by name (`stored:<name>`).
static STORED: Mutex<Vec<(String, Vec<u64>)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the player steers with while the menu is closed: forward, right
/// and up from -1 to 1, and whether faster.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Steer {
    pub forward: f32,
    pub right: f32,
    pub up: f32,
    pub fast: bool,
}

pub(crate) fn set_steer(s: Steer) {
    *lock(&STEER) = s;
}

/// Asks for an item's ops to run at the next frame of play; not while a
/// run of the same item is still going on (waiting for a later frame).
pub(crate) fn enqueue(action: usize, which: Which, inputs: Inputs) {
    let mut queue = lock(&QUEUE);
    if queue.iter().chain(lock(&LATER).iter()).any(|j| j.action == action) {
        if let Some(a) = LOADED.get().and_then(|l| l.spec.actions.get(action)) {
            println!("trainer        {}: not done: still running", a.label);
        }
        lock(&OUTCOMES).push(Outcome::Failed(action, "still running".to_owned()));
        return;
    }
    queue.push(Job { action, which, inputs, next: 0, wake: 0, tries: 0, cache: Vec::new(), scratch: Vec::new() });
}

/// A toggle's hold ops run every frame from the next on (`Some`), or no
/// longer (`None`).
pub(crate) fn hold(action: usize, inputs: Option<Inputs>) {
    let mut holds = lock(&HOLDS);
    holds.retain(|(a, _)| *a != action);
    if let Some(i) = inputs {
        holds.push((action, i));
    }
}

pub(crate) fn take_outcomes() -> Vec<Outcome> {
    std::mem::take(&mut *lock(&OUTCOMES))
}

pub(crate) fn readout(action: usize) -> Option<String> {
    lock(&READOUTS).iter().find(|(a, _)| *a == action).map(|(_, t)| t.clone())
}

pub(crate) fn set_reading(on: bool) {
    READING.store(on, Ordering::Relaxed);
}

/// Whether frames of play are ticking (the title is in play).
pub(crate) fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub(crate) fn hooked() -> bool {
    HOOKED.load(Ordering::Acquire) && VM_HOOKED.load(Ordering::Acquire)
}

/// At the start of a frame of play, on the title's update thread (the
/// in-game tick's detour): counts it; the frame's run is done in the
/// script VM ([`vm_entering`]).
pub fn tick() {
    if ENABLED.load(Ordering::Relaxed) {
        TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// How a run's ops ended this frame.
enum Step {
    Done,
    Failed(String),
    /// To go on at a later frame.
    Later,
}

/// Runs `job`'s ops from where it is, in frame `n`, until they end or
/// wait.
fn run_job(l: &Loaded, job: &mut Job, n: u64) -> Step {
    let a = &l.spec.actions[job.action];
    let ops = match job.which {
        Which::Ops => &a.ops,
        Which::Off => &a.off,
    };
    let mut ctx = Ctx {
        spec: &l.spec,
        inputs: &job.inputs,
        cache: std::mem::take(&mut job.cache),
        scratch: std::mem::take(&mut job.scratch),
        missing: None,
    };
    let mut step = Step::Done;
    while let Some(op) = ops.get(job.next) {
        match ctx.run(op) {
            Ok(Ran::Next) => {
                job.next += 1;
                job.tries = 0;
            }
            Ok(Ran::Wait(frames)) => {
                job.next += 1;
                job.wake = n + frames;
                step = Step::Later;
                break;
            }
            Ok(Ran::Refused(r)) if job.tries < r.retries => {
                job.tries += 1;
                job.wake = n + r.every;
                step = Step::Later;
                break;
            }
            Ok(Ran::Refused(r)) => {
                step = Step::Failed(r.fail.clone());
                break;
            }
            Err(e) => {
                step = Step::Failed(ctx.missing.take().unwrap_or(e));
                break;
            }
        }
    }
    if let Step::Failed(_) = step {
        // Undo what can be undone; what fails in that is only logged.
        ctx.missing = None;
        for op in &a.on_fail {
            if let Err(e) = ctx.run(op) {
                tracing::warn!("trainer: {}: on_fail: {e}", a.id);
            }
        }
    }
    job.cache = ctx.cache;
    job.scratch = ctx.scratch;
    step
}

/// What the menu asked for, what the toggles hold, and the readouts, in
/// frame of play `n`, inside a script's run of the VM.
fn run_frame(n: u64) {
    let Some(l) = LOADED.get() else { return };
    let mut jobs = std::mem::take(&mut *lock(&QUEUE));
    {
        let mut later = lock(&LATER);
        let (due, wait): (Vec<Job>, Vec<Job>) = std::mem::take(&mut *later).into_iter().partition(|j| j.wake <= n);
        *later = wait;
        jobs.splice(0..0, due);
    }
    for mut job in jobs {
        let a = &l.spec.actions[job.action];
        if let Err(e) = &l.usable[job.action] {
            lock(&OUTCOMES).push(Outcome::Failed(job.action, e.clone()));
            continue;
        }
        let outcome = match run_job(l, &mut job, n) {
            Step::Later => {
                lock(&LATER).push(job);
                continue;
            }
            Step::Done => {
                let line = done_line(a, &job);
                println!("trainer        {line}");
                Outcome::Done(line)
            }
            Step::Failed(e) => {
                println!("trainer        {}: not done: {e}", a.label);
                Outcome::Failed(job.action, e)
            }
        };
        lock(&OUTCOMES).push(outcome);
    }
    let holds = lock(&HOLDS).clone();
    for (action, inputs) in holds {
        let a = &l.spec.actions[action];
        let mut ctx = Ctx { spec: &l.spec, inputs: &inputs, cache: Vec::new(), scratch: Vec::new(), missing: None };
        let result = a.hold.iter().try_for_each(|op| match ctx.run(op) {
            Ok(Ran::Refused(r)) => Err(r.fail.clone()),
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        });
        if let Err(e) = result {
            // Not there for now (no player between two scenes): kept, tried
            // at the next frame; anything else switches the toggle off.
            if ctx.missing.is_some() {
                continue;
            }
            println!("trainer        {}: switched off: {e}", a.label);
            lock(&HOLDS).retain(|(x, _)| *x != action);
            lock(&OUTCOMES).push(Outcome::Dropped(action, e));
        }
    }
    // The readouts about four times a second while the menu is open.
    // A test reads them with the menu closed too.
    let testing = *TESTING.get_or_init(|| std::env::var_os("LARP_TRAINER_KEYS").is_some());
    if (READING.load(Ordering::Relaxed) || testing) && n >= LAST_READ.load(Ordering::Relaxed) + 15 {
        LAST_READ.store(n, Ordering::Relaxed);
        let mut out = Vec::new();
        for (i, a) in l.spec.actions.iter().enumerate() {
            let Kind::Readout { reads, format } = &a.kind else { continue };
            if l.usable[i].is_err() {
                continue;
            }
            let inputs = Inputs::default();
            let mut ctx = Ctx { spec: &l.spec, inputs: &inputs, cache: Vec::new(), scratch: Vec::new(), missing: None };
            let values: Result<Vec<f64>, String> =
                reads.iter().map(|r| ctx.arg(r).map(|v| r.ty.number(v.first().copied().unwrap_or(0)))).collect();
            let text = match values {
                Ok(v) => fill(format, &v),
                Err(_) if ctx.missing.is_some() => "-".to_owned(),
                Err(_) => "?".to_owned(),
            };
            out.push((i, text));
        }
        // A test (`LARP_TRAINER_KEYS`) reads the readouts from the log.
        if testing {
            let before = lock(&READOUTS).clone();
            for (i, text) in &out {
                if !before.iter().any(|(b, t)| b == i && t == text) {
                    println!("trainer        {} reads {text} (frame {n})", l.spec.actions[*i].label);
                }
            }
        }
        *lock(&READOUTS) = out;
    }
}

/// The log's and the note's line for a run that was done.
fn done_line(a: &spec::Action, job: &Job) -> String {
    let value = match (&a.kind, job.which) {
        (Kind::Toggle, Which::Ops) => " on".to_owned(),
        (Kind::Toggle, Which::Off) => " off".to_owned(),
        (Kind::Slider { .. }, _) => format!(" = {}", number_text(job.inputs.slider)),
        (Kind::List { items }, _) => items
            .iter()
            .find(|it| it.values == job.inputs.picks && it.text == job.inputs.text)
            .map(|it| format!(" = {}", it.label))
            .unwrap_or_default(),
        (Kind::Text { .. }, _) => format!(" = {}", job.inputs.text),
        _ => String::new(),
    };
    format!("{}{value}: done", a.label)
}

/// A number as short as it reads: no fraction when it is whole.
pub(crate) fn number_text(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// `format` with `{n}` replaced by `values[n]`, `{n:0w}` zero-padded to
/// `w` digits, `{n:.p}` with `p` decimals.
fn fill(format: &str, values: &[f64]) -> String {
    let mut out = String::new();
    let mut rest = format;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let Some((inside, tail)) = after.split_once('}') else {
            out.push('{');
            rest = after;
            continue;
        };
        let (index, spec) = inside.split_once(':').unwrap_or((inside, ""));
        match index.parse::<usize>().ok().and_then(|i| values.get(i)) {
            Some(&v) => {
                if let Some(p) = spec.strip_prefix('.').and_then(|p| p.parse::<usize>().ok()) {
                    out.push_str(&format!("{v:.p$}"));
                } else if let Some(w) = spec.strip_prefix('0').and_then(|w| w.parse::<usize>().ok()) {
                    out.push_str(&format!("{:0w$}", v as i64));
                } else {
                    out.push_str(&number_text(v));
                }
            }
            None => {
                out.push('{');
                out.push_str(inside);
                out.push('}');
            }
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// A native's context, as the script VM gives it to a handler: where its
/// argument slots are and where its result slots go, and how many of each.
#[repr(C)]
struct NativeContext {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

/// What an op came to (an error aside).
enum Ran<'a> {
    Next,
    /// The rest waits this many frames.
    Wait(u64),
    /// Its first result was zero where it was required not to be.
    Refused(&'a spec::Require),
}

/// A run of ops: the spec, the item's values, the sources read so far
/// (each read once a run), its scratch bytes, and, when a source it needed
/// was not there, what to say.
struct Ctx<'a> {
    spec: &'a Spec,
    inputs: &'a Inputs,
    cache: Vec<(String, Vec<u64>)>,
    scratch: Vec<(String, Box<[u64; 8]>)>,
    missing: Option<String>,
}

impl Ctx<'_> {
    fn source(&mut self, name: &str) -> Result<Vec<u64>, String> {
        if let Some((_, v)) = self.cache.iter().find(|(n, _)| n == name) {
            return Ok(v.clone());
        }
        let src = self.spec.source(name).ok_or_else(|| format!("no source `{name}`"))?;
        let not_there = |ctx: &mut Self| {
            let say = src.missing.clone().unwrap_or_else(|| format!("{name} is not there"));
            ctx.missing = Some(say.clone());
            say
        };
        let value = match &src.def {
            SourceDef::Call { rva, args, ty } => {
                let slots = self.slots(args)?;
                if slots.len() > guest::MAX_ARGS {
                    return Err(format!("{name}: more than {} arguments", guest::MAX_ARGS));
                }
                // SAFETY: a title function whose first bytes are the spec's
                // (checked at the start), inside a script's run of the VM.
                let (rax, xmm0) = unsafe { guest::call(guest::at(*rva), &slots) };
                vec![if ty.is_float() { ty.read_le(&xmm0.to_le_bytes()[..ty.size()]) } else { ty.read_le(&rax.to_le_bytes()[..ty.size()]) }]
            }
            SourceDef::Native { rva, args, ret } => {
                let slots = self.slots(args)?;
                self.native(*rva, &slots, *ret)?
            }
            SourceDef::Address(p) => vec![self.place(p)? as u64],
            SourceDef::Read(p, ty) => {
                let at = self.place(p)?;
                let bytes = guest::read_bytes(at, ty.size()).ok_or_else(|| format!("{name}: {at:#x} cannot be read"))?;
                vec![ty.read_le(&bytes)]
            }
            SourceDef::First(names) => {
                let mut found = None;
                for n in names {
                    match self.source(n) {
                        Ok(v) => {
                            found = Some(v);
                            break;
                        }
                        Err(_) if self.missing.is_some() => self.missing = None,
                        Err(e) => return Err(e),
                    }
                }
                match found {
                    Some(v) => v,
                    None => return Err(not_there(self)),
                }
            }
        };
        if src.nonzero && value.iter().all(|&v| v == 0) {
            return Err(not_there(self));
        }
        self.cache.push((name.to_owned(), value.clone()));
        Ok(value)
    }

    /// Calls the native whose handler is at `rva` with `args` slots, and
    /// returns its `ret` result slots.
    fn native(&mut self, rva: usize, args: &[u64], ret: usize) -> Result<Vec<u64>, String> {
        if args.len() > ARG_SLOTS {
            return Err(format!("more than {ARG_SLOTS} argument slots"));
        }
        let mut arg_slots = [0u64; ARG_SLOTS];
        arg_slots[..args.len()].copy_from_slice(args);
        let mut ret_slots = [0u64; RET_SLOTS];
        let context = NativeContext {
            args: arg_slots.as_mut_ptr(),
            ret: if ret == 0 { std::ptr::null_mut() } else { ret_slots.as_mut_ptr() },
            argc: args.len() as i32,
            retc: ret as i32,
        };
        // SAFETY: a native's handler whose first bytes are the spec's
        // (checked at the start), given a context that lives across the
        // call with room for every slot, inside a script's run of the VM.
        unsafe { guest::call(guest::at(rva), &[&context as *const NativeContext as u64]) };
        Ok(ret_slots[..ret].to_vec())
    }

    fn slots(&mut self, args: &[Arg]) -> Result<Vec<u64>, String> {
        let mut out = Vec::new();
        for a in args {
            out.extend(self.arg(a)?);
        }
        Ok(out)
    }

    /// The address of the run's scratch bytes named `name` (zeroed when
    /// first asked for).
    fn scratch(&mut self, name: &str) -> usize {
        if let Some((_, b)) = self.scratch.iter().find(|(n, _)| n == name) {
            return b.as_ptr() as usize;
        }
        let b = Box::new([0u64; 8]);
        let at = b.as_ptr() as usize;
        self.scratch.push((name.to_owned(), b));
        at
    }

    /// An argument's slots (one, or a source's several).
    fn arg(&mut self, a: &Arg) -> Result<Vec<u64>, String> {
        let raw = !a.at.is_empty();
        let mut v = match &a.from {
            From::Int(i) if raw => vec![*i as u64],
            From::Int(i) => vec![a.ty.int_bits(*i)],
            From::Float(f) => vec![a.ty.bits(*f)],
            From::Slider => vec![a.ty.bits(self.inputs.slider)],
            From::Pick if self.inputs.picks.is_empty() => vec![a.ty.bits(self.inputs.pick)],
            From::Pick => self.inputs.picks.iter().map(|&p| a.ty.bits(p)).collect(),
            From::On => vec![a.ty.int_bits(i64::from(self.inputs.on))],
            From::Text => vec![guest::string(&self.inputs.text) as u64],
            From::TextHash => vec![a.ty.int_bits(i64::from(guest::joaat(&self.inputs.text)))],
            From::TextHash64 => vec![guest::murmur64(&self.inputs.text)],
            From::Scratch(name) => vec![self.scratch(name) as u64],
            From::Stored(name) => match lock(&STORED).iter().find(|(n, _)| n == name) {
                Some((_, v)) => v.clone(),
                None => {
                    let say = format!("nothing kept as `{name}` yet");
                    self.missing = Some(say.clone());
                    return Err(say);
                }
            },
            From::Vec3(parts) => {
                let mut xyz = [0f32; 3];
                for (out, p) in xyz.iter_mut().zip(parts.iter()) {
                    *out = self.number(p)? as f32;
                }
                return Ok(vec![
                    u64::from(xyz[0].to_bits()) | (u64::from(xyz[1].to_bits()) << 32),
                    u64::from(xyz[2].to_bits()),
                ]);
            }
            From::Steer { position, facing, speed } => {
                let at = self.arg(position)?;
                let lane = |i: usize| f32::from_bits((at.get(i / 2).copied().unwrap_or(0) >> (32 * (i % 2))) as u32);
                let (fx, fy) = (self.number(&facing[0])? as f32, self.number(&facing[1])? as f32);
                let length = fx.hypot(fy);
                let (fx, fy) = if length > 1e-3 { (fx / length, fy / length) } else { (0.0, 1.0) };
                let s = *lock(&STEER);
                let step = *speed as f32 * if s.fast { 3.0 } else { 1.0 };
                // Right of a facing (x, y) is (y, -x).
                let (x, y, z) = (
                    lane(0) + (fx * s.forward + fy * s.right) * step,
                    lane(1) + (fy * s.forward - fx * s.right) * step,
                    lane(2) + s.up * step,
                );
                return Ok(vec![u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32), u64::from(z.to_bits())]);
            }
            From::Source(name) => self.source(name)?,
            From::Rva(r) => vec![guest::at(*r) as u64],
        };
        if let Some(s) = a.slot {
            let one = *v.get(s).ok_or_else(|| format!("no slot {s} in the value"))?;
            v = vec![one];
        }
        if let Some(n) = a.lane {
            let bytes: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
            let lane = bytes.get(4 * n..4 * n + 4).ok_or_else(|| format!("no lane {n} in the value"))?;
            v = vec![a.ty.read_le(&lane[..a.ty.size()])];
        }
        if raw {
            let start = *v.first().ok_or("no value")? as usize;
            let at = guest::walk(start, &a.at).ok_or_else(|| format!("a chain from {start:#x} breaks"))?;
            let bytes = guest::read_bytes(at, a.ty.size()).ok_or_else(|| format!("{at:#x} cannot be read"))?;
            v = vec![a.ty.read_le(&bytes)];
        }
        if a.scale.is_some() || a.add.is_some() {
            let x = a.ty.number(*v.first().ok_or("no value")?);
            v = vec![a.ty.bits(x * a.scale.unwrap_or(1.0) + a.add.unwrap_or(0.0))];
        }
        Ok(v)
    }

    /// An argument's number (its first slot, as its type).
    fn number(&mut self, a: &Arg) -> Result<f64, String> {
        let v = self.arg(a)?;
        Ok(a.ty.number(*v.first().ok_or("no value")?))
    }

    fn place(&mut self, p: &Place) -> Result<usize, String> {
        let start = match &p.root {
            Root::Rva(r) => guest::at(*r),
            Root::Source(name) => *self.source(name)?.first().ok_or("no value")? as usize,
        };
        guest::walk(start, &p.offsets).ok_or_else(|| format!("a chain from {start:#x} breaks"))
    }

    fn run<'o>(&mut self, op: &'o Op) -> Result<Ran<'o>, String> {
        let first = match op {
            Op::Call { rva, args, .. } => {
                let slots = self.slots(args)?;
                if slots.len() > guest::MAX_ARGS {
                    return Err(format!("more than {} arguments", guest::MAX_ARGS));
                }
                // SAFETY: a title function whose first bytes are the spec's
                // (checked at the start), inside a script's run of the VM.
                unsafe { guest::call(guest::at(*rva), &slots) }.0
            }
            Op::Native { rva, args, ret, .. } => {
                let slots = self.slots(args)?;
                self.native(*rva, &slots, *ret)?.first().copied().unwrap_or(0)
            }
            Op::Write { place, value } => {
                let at = self.place(place)?;
                let v = self.arg(value)?;
                if v.len() != 1 {
                    return Err("a write writes one slot (`slot` picks it)".into());
                }
                let bytes = v[0].to_le_bytes();
                if !guest::write_bytes(at, &bytes[..value.ty.size()]) {
                    return Err(format!("{at:#x} cannot be written"));
                }
                return Ok(Ran::Next);
            }
            Op::Wait { frames } => return Ok(Ran::Wait(*frames)),
            Op::Store { name, value } => {
                let v = self.arg(value)?;
                let mut stored = lock(&STORED);
                stored.retain(|(n, _)| n != name);
                stored.push((name.clone(), v));
                return Ok(Ran::Next);
            }
        };
        let (Op::Call { require: Some(r), .. } | Op::Native { require: Some(r), .. }) = op else {
            return Ok(Ran::Next);
        };
        let held = match &r.check {
            // A bool or int result: its low 32 bits.
            None => first as u32 != 0,
            Some(c) => {
                let root = match &c.of {
                    Some(of) => self.arg(of)?.first().copied().unwrap_or(0),
                    None => first,
                };
                guest::walk(root as usize, &c.at)
                    .and_then(|at| guest::read_bytes(at, c.ty.size()))
                    .is_some_and(|b| c.ty.read_le(&b) & c.mask == c.equals)
            }
        };
        Ok(if held { Ran::Next } else { Ran::Refused(r) })
    }
}

/// The loaded spec, if the trainer is set up.
fn loaded() -> Option<&'static Loaded> {
    LOADED.get()
}

#[cfg(test)]
mod tests {
    use super::fill;

    #[test]
    fn readout_formats_fill_pad_and_round() {
        assert_eq!(fill("{0:02}:{1:02}", &[7.0, 5.0]), "07:05");
        assert_eq!(fill("x {0:.1} y {1}", &[1.26, 3.0]), "x 1.3 y 3");
        assert_eq!(fill("{2} {", &[1.0]), "{2} {");
    }
}
