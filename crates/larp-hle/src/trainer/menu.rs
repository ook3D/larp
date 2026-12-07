//! The trainer's menu: F4 shows or hides it at the left of the picture
//! (`larp_gpu::overlay::show_at_side`), drawn as the settings menu is. The
//! arrows, Enter, Escape and Backspace drive it, or a pad's d-pad (or left
//! stick), A and B; a pad opens and closes it with both sticks pressed in.
//! While it is open, and until everything is let go after it closes, the
//! title gets no pad or keyboard input (`crate::modules::gameinput` gives
//! it pads at rest and no keys), so nothing held while it was open stays
//! pressed in the game.
//!
//! The first page lists the spec's categories, a category its items. An
//! item runs on the title's thread at its next frame of play
//! (`super::enqueue`); what came of it is the note under the list.
//!
//! `LARP_TRAINER_KEYS=<file>`, for tests: a file at that path is read and
//! removed, and the keys it names (`F4 DOWN ENTER text:adder ESC`, ...)
//! are pressed one after another, each for a few polls.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use super::spec::Kind;
use super::{Inputs, Outcome, Steer, Which};

/// The pad's share, as `crate::modules::gameinput` gives it: bits of what
/// its buttons hold.
pub const PAD_UP: u32 = 1;
pub const PAD_DOWN: u32 = 2;
pub const PAD_LEFT: u32 = 4;
pub const PAD_RIGHT: u32 = 8;
pub const PAD_CONFIRM: u32 = 0x10;
pub const PAD_BACK: u32 = 0x20;
pub const PAD_TOGGLE: u32 = 0x40;

/// The menu's actions: the pad's bits, and Backspace's own (it erases a
/// character while text is typed, and goes back otherwise).
const UP: u32 = PAD_UP;
const DOWN: u32 = PAD_DOWN;
const LEFT: u32 = PAD_LEFT;
const RIGHT: u32 = PAD_RIGHT;
const CONFIRM: u32 = PAD_CONFIRM;
const BACK: u32 = PAD_BACK;
const TOGGLE: u32 = PAD_TOGGLE;
const ERASE: u32 = 0x80;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

/// Virtual keys.
const VK_BACK: u8 = 0x08;
const VK_RETURN: u8 = 0x0D;
const VK_ESCAPE: u8 = 0x1B;
const VK_LEFT: u8 = 0x25;
const VK_UP: u8 = 0x26;
const VK_RIGHT: u8 = 0x27;
const VK_DOWN: u8 = 0x28;
const VK_F4: u8 = 0x73;

const KEYS: [(u8, u32); 8] = [
    (VK_F4, TOGGLE),
    (VK_UP, UP),
    (VK_DOWN, DOWN),
    (VK_LEFT, LEFT),
    (VK_RIGHT, RIGHT),
    (VK_RETURN, CONFIRM),
    (VK_ESCAPE, BACK),
    (VK_BACK, ERASE),
];

const COLUMNS: u16 = 50;
/// Rows of the list; it scrolls past them.
const VISIBLE: usize = 12;
const LABEL_AT: u16 = 2;
/// Rows of the selected item's description.
const ABOUT_ROWS: usize = 2;

/// An item's own values.
#[derive(Debug, Clone, Default)]
struct Values {
    slider: f64,
    pick: usize,
    on: bool,
    text: String,
}

struct Menu {
    open: bool,
    /// The category shown; none: the list of categories.
    category: Option<usize>,
    /// The cursor on the first page, and in each category.
    root_cursor: usize,
    cursors: Vec<usize>,
    top: usize,
    values: Vec<Values>,
    /// The text item being typed into.
    typing: Option<usize>,
    held: u32,
    keys: Vec<u8>,
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing until all is let go.
    swallow: bool,
    note: Option<(String, Tone)>,
    shown: Option<Panel>,
    refreshed: Instant,
    script: Script,
}

static MENU: Mutex<Option<Menu>> = Mutex::new(None);
static OPEN: AtomicBool = AtomicBool::new(false);

/// Whether the menu is shown (and takes the input).
pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

fn new_menu() -> Option<Menu> {
    let l = super::loaded()?;
    let values = l
        .spec
        .actions
        .iter()
        .map(|a| match &a.kind {
            Kind::Slider { default, .. } => Values { slider: *default, ..Values::default() },
            Kind::Text { default, .. } => Values { text: default.clone(), ..Values::default() },
            _ => Values::default(),
        })
        .collect();
    Some(Menu {
        open: false,
        category: None,
        root_cursor: 0,
        cursors: vec![0; l.spec.categories().len()],
        top: 0,
        values,
        typing: None,
        held: 0,
        keys: Vec::new(),
        repeat: None,
        swallow: false,
        note: l.problem.clone().map(|p| (p, Tone::Fixed)),
        shown: None,
        refreshed: Instant::now(),
        script: Script::from_env(),
    })
}

/// The trainer's share of a poll of the input: `pad` the pad actions held
/// (`PAD_*`), `stick` the pads' steering (forward, right, up: -1 to 1,
/// for items that move the player, `from = "steer"`), `keys` the virtual
/// keys held, `anything` whether anything is pressed at all. Returns true
/// if the title is to get no input from this poll.
pub fn input(pad: u32, stick: [f32; 3], keys: &[u8], anything: bool) -> bool {
    if !super::active() {
        return false;
    }
    let mut guard = MENU.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = new_menu();
    }
    let Some(m) = guard.as_mut() else {
        return false;
    };
    let mut keys = keys.to_vec();
    if let Some(c) = m.script.poll(&mut keys) {
        command(m, &c);
    }
    let anything = anything || !keys.is_empty();
    let held = KEYS.iter().filter(|(vk, _)| keys.contains(vk)).fold(pad, |all, (_, a)| all | a);
    let pressed = held & !m.held;
    m.held = held;
    let new_keys: Vec<u8> = keys.iter().copied().filter(|k| !m.keys.contains(k)).collect();
    let shift = keys.iter().any(|&k| matches!(k, 0x10 | 0xA0 | 0xA1));
    m.keys = keys;
    for outcome in super::take_outcomes() {
        match outcome {
            Outcome::Done(line) => m.note = Some((line, Tone::Now)),
            Outcome::Failed(a, e) => m.note = Some((format!("{}: {e}", label(a)), Tone::Fixed)),
            Outcome::Dropped(a, e) => {
                m.values[a].on = false;
                m.note = Some((format!("{} switched off: {e}", label(a)), Tone::Fixed));
            }
        }
        m.shown = None;
    }
    // The settings menu has the input while it is open.
    if !m.open && crate::settings::is_open() {
        return false;
    }
    if pressed & TOGGLE != 0 {
        if m.open {
            close(m);
        } else {
            m.open = true;
            m.swallow = false;
            m.shown = None;
            OPEN.store(true, Ordering::Relaxed);
            super::set_reading(true);
            show(m);
        }
        return true;
    }
    if !m.open {
        if m.swallow && anything {
            super::set_steer(Steer::default());
            return true;
        }
        m.swallow = false;
        super::set_steer(steer(stick, &m.keys));
        return false;
    }
    super::set_steer(Steer::default());
    let now = Instant::now();
    let mut act = pressed;
    match m.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            m.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => m.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            m.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if let Some(item) = m.typing {
        type_into(m, item, &new_keys, shift, act);
    } else if act != 0 {
        act_on(m, act);
    }
    if m.open && (act != 0 || !new_keys.is_empty() || m.shown.is_none() || now >= m.refreshed + Duration::from_millis(250)) {
        m.refreshed = now;
        show(m);
    }
    true
}

/// The steering held while the menu is closed: W and S (or the left
/// stick) forward and back, A and D (the left stick) left and right, E
/// and Q (the triggers) up and down, Shift three times as fast.
fn steer(stick: [f32; 3], keys: &[u8]) -> Steer {
    let held = |vk: u8| keys.contains(&vk);
    let axis = |plus: u8, minus: u8, pad: f32| {
        let k = f32::from(u8::from(held(plus))) - f32::from(u8::from(held(minus)));
        if k != 0.0 { k } else if pad.abs() > 0.2 { pad } else { 0.0 }
    };
    Steer {
        forward: axis(0x57, 0x53, stick[0]),
        right: axis(0x44, 0x41, stick[1]),
        up: axis(0x45, 0x51, stick[2]),
        fast: keys.iter().any(|&k| matches!(k, 0x10 | 0xA0 | 0xA1)),
    }
}

fn close(m: &mut Menu) {
    m.open = false;
    m.typing = None;
    m.repeat = None;
    m.swallow = true;
    m.shown = None;
    OPEN.store(false, Ordering::Relaxed);
    super::set_reading(false);
    overlay::hide_side();
}

fn label(action: usize) -> String {
    super::loaded().map(|l| l.spec.actions[action].label.clone()).unwrap_or_default()
}

/// The items of category `c`, by index in the spec.
fn items(c: usize) -> Vec<usize> {
    let Some(l) = super::loaded() else { return Vec::new() };
    let cats = l.spec.categories();
    let Some(name) = cats.get(c) else { return Vec::new() };
    (0..l.spec.actions.len()).filter(|&i| l.spec.actions[i].category == *name).collect()
}

fn rows_shown(m: &Menu) -> usize {
    match m.category {
        None => super::loaded().map_or(0, |l| l.spec.categories().len()),
        Some(c) => items(c).len(),
    }
}

fn cursor(m: &mut Menu) -> &mut usize {
    match m.category {
        None => &mut m.root_cursor,
        Some(c) => &mut m.cursors[c],
    }
}

fn keep_in_view(m: &mut Menu) {
    let at = *cursor(m);
    if at < m.top {
        m.top = at;
    } else if at >= m.top + VISIBLE {
        m.top = at + 1 - VISIBLE;
    }
}

fn inputs(l: &super::Loaded, a: usize, v: &Values) -> Inputs {
    match &l.spec.actions[a].kind {
        Kind::List { items } => {
            let (picks, text) = items.get(v.pick).map_or((vec![0.0], String::new()), |it| (it.values.clone(), it.text.clone()));
            Inputs { slider: v.slider, pick: picks[0], picks, on: v.on, text }
        }
        _ => Inputs { slider: v.slider, pick: 0.0, picks: vec![0.0], on: v.on, text: v.text.clone() },
    }
}

/// Asks for an item's ops, saying in the note when they will run.
fn run(m: &mut Menu, a: usize, which: Which) {
    let Some(l) = super::loaded() else { return };
    super::enqueue(a, which, inputs(l, a, &m.values[a]));
    m.note = Some(if !super::hooked() {
        ("no hook of the game's frame: nothing runs".to_owned(), Tone::Fixed)
    } else if super::ticks() == 0 {
        (format!("{}: waits for the game to be in play", l.spec.actions[a].label), Tone::Later)
    } else {
        (format!("{}...", l.spec.actions[a].label), Tone::Later)
    });
}

fn act_on(m: &mut Menu, act: u32) {
    let Some(l) = super::loaded() else { return };
    let count = rows_shown(m);
    if act & UP != 0 && count > 0 {
        let c = cursor(m);
        *c = if *c == 0 { count - 1 } else { *c - 1 };
        keep_in_view(m);
    }
    if act & DOWN != 0 && count > 0 {
        let c = cursor(m);
        *c = (*c + 1) % count;
        keep_in_view(m);
    }
    if act & (BACK | ERASE) != 0 {
        if m.category.is_some() {
            m.category = None;
            m.top = 0;
            keep_in_view(m);
        } else if act & BACK != 0 {
            close(m);
        }
        return;
    }
    let Some(c) = m.category else {
        if act & (CONFIRM | RIGHT) != 0 && count > 0 {
            m.category = Some(m.root_cursor.min(count - 1));
            m.top = 0;
            keep_in_view(m);
        }
        return;
    };
    let list = items(c);
    let Some(&a) = list.get(m.cursors[c]) else { return };
    let action = &l.spec.actions[a];
    if act & (LEFT | RIGHT | CONFIRM) == 0 {
        return;
    }
    if let Err(e) = &l.usable[a] {
        m.note = Some((format!("unavailable: {e}"), Tone::Fixed));
        return;
    }
    let step: i32 = if act & LEFT != 0 { -1 } else if act & RIGHT != 0 { 1 } else { 0 };
    match &action.kind {
        Kind::Slider { min, max, step: by, live, .. } if step != 0 => {
            let v = &mut m.values[a].slider;
            *v = (*v + f64::from(step) * by).clamp(*min, *max);
            if *live {
                run(m, a, Which::Ops);
            }
        }
        Kind::List { items } if step != 0 => {
            let n = items.len() as i64;
            let p = &mut m.values[a].pick;
            *p = ((*p as i64 + i64::from(step)).rem_euclid(n)) as usize;
        }
        _ if act & CONFIRM == 0 => {}
        Kind::Button | Kind::Slider { .. } | Kind::List { .. } => run(m, a, Which::Ops),
        Kind::Toggle => {
            let on = !m.values[a].on;
            switch(m, a, on);
        }
        Kind::Text { .. } => {
            m.typing = Some(a);
            m.note = Some(("type, Enter to apply, Esc to stop".to_owned(), Tone::Dim));
        }
        Kind::Readout { .. } => {}
    }
}

/// Switches toggle `a` on or off: its `on` ops and its hold, or its `off`
/// ops.
fn switch(m: &mut Menu, a: usize, on: bool) {
    let Some(l) = super::loaded() else { return };
    let action = &l.spec.actions[a];
    m.values[a].on = on;
    let held = inputs(l, a, &m.values[a]);
    if on {
        if !action.ops.is_empty() {
            run(m, a, Which::Ops);
        }
        if !action.hold.is_empty() {
            super::hold(a, Some(held));
            if action.ops.is_empty() {
                m.note = Some((format!("{}: on", action.label), Tone::Now));
                println!("trainer        {}: on", action.label);
            }
        }
    } else {
        super::hold(a, None);
        if !action.off.is_empty() {
            run(m, a, Which::Off);
        } else {
            m.note = Some((format!("{}: off", action.label), Tone::Now));
            println!("trainer        {}: off", action.label);
        }
    }
}

/// A test's command (`LARP_TRAINER_KEYS`): `do:<id>` uses an item,
/// `on:<id>` / `off:<id>` switches a toggle, `set:<id>=<value>` sets a
/// slider's number, a list's item (its label, or its index) or a text.
fn command(m: &mut Menu, c: &str) {
    let Some(l) = super::loaded() else { return };
    let (verb, rest) = c.split_once(':').unwrap_or((c, ""));
    let (id, value) = rest.split_once('=').unwrap_or((rest, ""));
    let Some(a) = l.spec.actions.iter().position(|x| x.id == id) else {
        println!("trainer        test: no item `{id}`");
        return;
    };
    if let Err(e) = &l.usable[a] {
        println!("trainer        test: {id} is unavailable: {e}");
        return;
    }
    match (verb, &l.spec.actions[a].kind) {
        ("do", Kind::Toggle) => {
            let on = !m.values[a].on;
            switch(m, a, on);
        }
        ("do", _) => run(m, a, Which::Ops),
        ("on", Kind::Toggle) => switch(m, a, true),
        ("off", Kind::Toggle) => switch(m, a, false),
        ("set", Kind::Slider { min, max, .. }) => {
            if let Ok(v) = value.parse::<f64>() {
                m.values[a].slider = v.clamp(*min, *max);
            }
        }
        ("set", Kind::List { items }) => {
            let by_label = items.iter().position(|it| it.label.eq_ignore_ascii_case(value) || it.text.eq_ignore_ascii_case(value));
            if let Some(i) = by_label.or_else(|| value.parse::<usize>().ok().filter(|&i| i < items.len())) {
                m.values[a].pick = i;
            }
        }
        ("set", Kind::Text { max, .. }) => m.values[a].text = value.chars().take(*max).collect(),
        _ => println!("trainer        test: `{c}` does not apply to {id}"),
    }
    m.shown = None;
}

/// A key's character in typed text (letters lower-cased unless shifted).
fn character(vk: u8, shift: bool) -> Option<char> {
    Some(match vk {
        b'A'..=b'Z' if shift => vk as char,
        b'A'..=b'Z' => (vk as char).to_ascii_lowercase(),
        b'0'..=b'9' if !shift => vk as char,
        0x60..=0x69 => (b'0' + vk - 0x60) as char,
        0x20 => ' ',
        0xBD if shift => '_',
        0xBD | 0x6D => '-',
        0xBE | 0x6E => '.',
        _ => return None,
    })
}

fn type_into(m: &mut Menu, item: usize, new_keys: &[u8], shift: bool, act: u32) {
    let Some(l) = super::loaded() else { return };
    let max = match &l.spec.actions[item].kind {
        Kind::Text { max, .. } => *max,
        _ => 32,
    };
    if act & CONFIRM != 0 {
        m.typing = None;
        run(m, item, Which::Ops);
        return;
    }
    if act & BACK != 0 {
        m.typing = None;
        m.note = None;
        return;
    }
    let text = &mut m.values[item].text;
    if act & ERASE != 0 {
        text.pop();
    }
    for &vk in new_keys {
        if let Some(c) = character(vk, shift)
            && text.chars().count() < max
        {
            text.push(c);
        }
    }
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

/// Words of `text` in lines of at most `width` characters.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// `text` at the right edge of the list.
fn right(text: String, tone: Tone) -> Span {
    let width = larp_core::i18n::display_width(&text) as u16;
    span(COLUMNS.saturating_sub(width + 1), text, tone)
}

/// An item's value as its row shows it.
fn value_text(m: &Menu, a: usize, selected: bool) -> Option<(String, Tone)> {
    let l = super::loaded()?;
    let action = &l.spec.actions[a];
    if l.usable[a].is_err() {
        return Some(("n/a".to_owned(), Tone::Dim));
    }
    let v = &m.values[a];
    let arrows = |t: String| if selected { format!("< {t} >") } else { t };
    Some(match &action.kind {
        Kind::Button => return None,
        Kind::Toggle if v.on => ("ON".to_owned(), Tone::Now),
        Kind::Toggle => ("OFF".to_owned(), Tone::Dim),
        Kind::Slider { .. } => (arrows(super::number_text(v.slider)), Tone::Value),
        Kind::List { items } => (arrows(items.get(v.pick).map(|it| it.label.clone()).unwrap_or_default()), Tone::Value),
        Kind::Text { .. } if m.typing == Some(a) => (format!("{}_", v.text), Tone::Heading),
        Kind::Text { .. } if v.text.is_empty() => ("(type)".to_owned(), Tone::Dim),
        Kind::Text { .. } => (v.text.clone(), Tone::Value),
        Kind::Readout { .. } => (super::readout(a).unwrap_or_else(|| "...".to_owned()), Tone::Value),
    })
}

fn panel(m: &Menu) -> Option<Panel> {
    let l = super::loaded()?;
    let cats = l.spec.categories();
    let mut rows = Vec::new();
    let heading = match m.category {
        None => "Categories".to_owned(),
        Some(c) => cats.get(c).map(|s| (*s).to_owned()).unwrap_or_default(),
    };
    rows.push(row(Band::Title, vec![span(1, "Trainer", Tone::Heading), right(heading, Tone::Value)]));
    rows.push(rule());
    let count = rows_shown(m);
    let at = match m.category {
        None => m.root_cursor,
        Some(c) => m.cursors[c],
    }
    .min(count.saturating_sub(1));
    let list = m.category.map(items).unwrap_or_default();
    for slot in 0..VISIBLE {
        let i = m.top + slot;
        if i >= count {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        }
        let selected = i == at;
        let band = if selected { Band::Selected } else { Band::Plain };
        let tone = if selected { Tone::Heading } else { Tone::Text };
        match m.category {
            None => {
                let in_it = (0..l.spec.actions.len()).filter(|&a| l.spec.actions[a].category == cats[i]);
                let usable = in_it.clone().filter(|&a| l.usable[a].is_ok()).count();
                let total = in_it.count();
                let tone = if usable == 0 { Tone::Dim } else { tone };
                rows.push(row(band, vec![span(LABEL_AT, cats[i], tone), right(format!("{usable}/{total}  >"), Tone::Dim)]));
            }
            Some(_) => {
                let a = list[i];
                let usable = l.usable[a].is_ok();
                let tone = if usable { tone } else { Tone::Dim };
                let mut spans = vec![span(LABEL_AT, l.spec.actions[a].label.clone(), tone)];
                if let Some((text, t)) = value_text(m, a, selected) {
                    spans.push(right(text, t));
                }
                rows.push(row(band, spans));
            }
        }
    }
    rows.push(rule());
    let (about, about_tone) = match m.category.and_then(|_| list.get(at)) {
        Some(&a) => match &l.usable[a] {
            Err(e) => (format!("Unavailable: {e}"), Tone::Fixed),
            Ok(()) => (l.spec.actions[a].about.clone(), Tone::Text),
        },
        None if m.category.is_none() => (format!("Spec: {}", l.from), Tone::Dim),
        None => (String::new(), Tone::Text),
    };
    let mut about = wrap(&about, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, about_tone)]));
    }
    let (note, note_tone) = m.note.clone().unwrap_or_else(|| (String::new(), Tone::Dim));
    rows.push(row(Band::Plain, vec![span(1, note, note_tone)]));
    rows.push(rule());
    let hints = if m.typing.is_some() {
        "Type  Enter apply  Backspace erase  Esc stop"
    } else if m.category.is_some() {
        "Arrows move/change  Enter use  Esc back  F4 hide"
    } else {
        "Arrows move  Enter open  Esc/F4 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    Some(Panel { columns: COLUMNS, rows })
}

fn show(m: &mut Menu) {
    let Some(p) = panel(m) else { return };
    if m.shown.as_ref() != Some(&p) {
        overlay::show_at_side(p.clone());
        m.shown = Some(p);
    }
}

/// Keys pressed by a test (`LARP_TRAINER_KEYS`): the file's path, the keys
/// still to press, and the one being pressed.
#[derive(Default)]
struct Script {
    path: Option<std::path::PathBuf>,
    looked: Option<Instant>,
    keys: VecDeque<Step>,
    pressing: Option<Press>,
    /// How long a key is held, and then let go (`WAIT`: ten times that).
    hold: Duration,
}

/// What a test asks for next: a key (held for longer than a press:
/// `hold:<key>=<ms>`), or a command ([`command`]).
enum Step {
    Key(u8),
    Hold(u8, Duration),
    Command(String),
}

/// A scripted key being pressed: held, then let go, each for at least one
/// poll and [`Script::hold`] (the title polls at its own pace, slower in
/// play than on its menus).
struct Press {
    key: u8,
    hold: Option<Duration>,
    since: Instant,
    polls: u32,
    held: bool,
}

impl Script {
    fn from_env() -> Script {
        Script {
            path: std::env::var_os("LARP_TRAINER_KEYS").map(Into::into),
            hold: Duration::from_millis(70),
            ..Script::default()
        }
    }

    /// The key named by `token` (a name, or one character).
    fn key(token: &str) -> Option<u8> {
        Some(match token.to_ascii_uppercase().as_str() {
            "F4" => VK_F4,
            "UP" => VK_UP,
            "DOWN" => VK_DOWN,
            "LEFT" => VK_LEFT,
            "RIGHT" => VK_RIGHT,
            "ENTER" | "RETURN" => VK_RETURN,
            "ESC" | "ESCAPE" => VK_ESCAPE,
            "BACK" | "BACKSPACE" => VK_BACK,
            "SPACE" => 0x20,
            "WAIT" => 0,
            t if t.len() == 1 && t.as_bytes()[0].is_ascii_alphanumeric() => t.as_bytes()[0],
            _ => return None,
        })
    }

    /// Adds the key being pressed, if any, to `keys`; or returns the
    /// command that is next.
    fn poll(&mut self, keys: &mut Vec<u8>) -> Option<String> {
        let Some(path) = &self.path else { return None };
        let now = Instant::now();
        if self.looked.is_none_or(|t| now >= t + Duration::from_millis(100)) {
            self.looked = Some(now);
            if let Ok(text) = std::fs::read_to_string(path)
                && std::fs::remove_file(path).is_ok()
            {
                for token in text.split_whitespace() {
                    if let Some(chars) = token.strip_prefix("text:") {
                        self.keys
                            .extend(chars.bytes().filter(u8::is_ascii_alphanumeric).map(|b| Step::Key(b.to_ascii_uppercase())));
                    } else if let Some((key, ms)) = token.strip_prefix("hold:").and_then(|t| t.split_once('=')) {
                        match (Script::key(key), ms.parse::<u64>()) {
                            (Some(k), Ok(ms)) => self.keys.push_back(Step::Hold(k, Duration::from_millis(ms))),
                            _ => tracing::warn!("trainer: LARP_TRAINER_KEYS: `{token}` is not `hold:<key>=<ms>`"),
                        }
                    } else if token.contains(':') {
                        self.keys.push_back(Step::Command(token.to_owned()));
                    } else if let Some(k) = Script::key(token) {
                        self.keys.push_back(Step::Key(k));
                    } else {
                        tracing::warn!("trainer: LARP_TRAINER_KEYS: `{token}` is not a key");
                    }
                }
            }
        }
        if self.pressing.is_none() {
            match self.keys.pop_front() {
                Some(Step::Command(c)) => return Some(c),
                Some(Step::Key(key)) => self.pressing = Some(Press { key, hold: None, since: now, polls: 0, held: true }),
                Some(Step::Hold(key, hold)) => {
                    self.pressing = Some(Press { key, hold: Some(hold), since: now, polls: 0, held: true });
                }
                None => {}
            }
        }
        let p = self.pressing.as_mut()?;
        if p.held && p.key != 0 {
            keys.push(p.key);
        }
        p.polls += 1;
        let hold = match p.hold {
            Some(h) if p.held => h,
            _ if p.key == 0 => self.hold * 10,
            _ => self.hold,
        };
        if p.polls >= 1 && now.duration_since(p.since) >= hold {
            if p.held {
                *p = Press { key: p.key, hold: None, since: now, polls: 0, held: false };
            } else {
                self.pressing = None;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Script, Step, character, wrap};

    #[test]
    fn typed_keys_become_characters() {
        assert_eq!(character(b'A', false), Some('a'));
        assert_eq!(character(b'A', true), Some('A'));
        assert_eq!(character(b'7', false), Some('7'));
        assert_eq!(character(0xBD, true), Some('_'));
        assert_eq!(character(0x70, false), None);
    }

    #[test]
    fn scripted_keys_are_held_then_let_go() {
        let mut s = Script { path: Some(std::path::PathBuf::from("no such file")), ..Script::default() };
        s.keys.extend([Step::Key(0x73), Step::Key(0x28)]);
        let mut seen = Vec::new();
        for _ in 0..6 {
            let mut keys = Vec::new();
            s.poll(&mut keys);
            seen.push(keys.first().copied().unwrap_or(0));
        }
        assert_eq!(seen, [0x73, 0, 0x28, 0, 0, 0], "one poll held and one let go each, with no hold time");
    }

    #[test]
    fn about_text_wraps_at_words() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    }
}
