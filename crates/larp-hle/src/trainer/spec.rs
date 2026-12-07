//! The trainer's spec: what its menu shows and what each item does to the
//! title, read from a TOML file (`toml`) so the title's addresses live in
//! data and not in code. The compiled-in default is `default.toml`;
//! README's trainer section, and that file's comments, give the schema.
//!
//! An item ("action") has a kind, which is how it is used in the menu, and
//! operations ("ops"), each a call of a title function, a call of one of
//! its script commands ("natives": the handler is given a context of
//! argument and result slots, `super::run`), or a write of its memory:
//!
//! | kind | menu | ops run |
//! |---|---|---|
//! | `call`, `write`, `button` | press | `ops` (or the one op given inline) |
//! | `toggle` | on / off | `on` when switched on, `off` when off, `hold` every frame while on |
//! | `slider` | a number, left / right | `ops` with `slider` set (at each change if `live`) |
//! | `list` | one of `items`, left / right | `ops` with `pick` set (the item's value) |
//! | `text` | typed text | `ops` with `text` set |
//! | `readout` | a value read from memory | none |
//!
//! An argument or a written value is a number (an integer passed as 64
//! bits, a float as an f32), a name (`slider`, `pick`, `on`, `text`,
//! `text_hash`, `text_hash64`, `scratch:<n>`, `stored:<n>`, or a
//! `[[source]]`), or a table `{ type, value | from, at }`:
//! `type` one of `i8 u8 i16 u16 i32 u32 i64 u64 f32 f64 bool ptr`, `at` a
//! pointer chain (`guest::walk`) to follow from the value and read `type`
//! at its end, `slot` one slot of a value of several (a native's result),
//! `lane` one four-byte lane of it (a position's `x`, `y`, `z`). A source
//! is a value the title gives on its own thread when an op needs it (the
//! player's ped, the waypoint): a call's or a native's result (a native's
//! of `ret` slots: a ped handle is two, a position two, x y z and a pad as
//! four f32), an address, or what is read at an address. An argument naming a source of
//! several slots passes them all, in order, unless `slot` picks one.
//! `add` and `scale` change a number (`value * scale + add`); a table of
//! `type = "vec3"` builds a position (two slots) from `x`, `y`, `z`, each
//! an argument. `scratch:<n>` is the address of 64 zeroed bytes kept for
//! the run (a native's out-parameter, read back with `at = [0]`);
//! `stored:<n>` what a `store` op kept. `{ from = "steer", position,
//! facing = [x, y], speed }` is a position moved by the steering held
//! while the menu is closed (W A S D, E and Q, Shift; the left stick and
//! the triggers) along the direction `facing` (the camera's): a noclip's
//! op, held every frame.
//!
//! Besides `call`, `native` and `write`, an op is `wait` (`frames`: the
//! rest of the ops run that many frames later) or `store` (`name`,
//! `value`: kept for later runs). A call or native may `require` its
//! first result to be non-zero (`require = true`), or to point at a value
//! that is `equals` under `mask` (`require = { at, type, mask, equals }`):
//! if not, it is tried again `retries` times
//! every `every` frames, then the run fails with `fail`. An item's
//! `on_fail` ops run when its ops fail.
//!
//! Every op that calls the title, and every source that does, names the
//! bytes expected at its function (`verify`); a write may name bytes of the
//! code that uses its address. They are compared with the image once, at
//! the start: an item any of whose ops or sources does not match is shown
//! greyed out and never runs.

use super::toml::Value;

/// A value's type as an argument or in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Bool,
    Ptr,
}

impl Ty {
    fn parse(s: &str) -> Option<Ty> {
        Some(match s {
            "i8" => Ty::I8,
            "u8" => Ty::U8,
            "i16" => Ty::I16,
            "u16" => Ty::U16,
            "i32" | "int" => Ty::I32,
            "u32" | "hash" => Ty::U32,
            "i64" => Ty::I64,
            "u64" => Ty::U64,
            "f32" | "float" => Ty::F32,
            "f64" => Ty::F64,
            "bool" => Ty::Bool,
            "ptr" | "pointer" => Ty::Ptr,
            _ => return None,
        })
    }

    pub fn size(self) -> usize {
        match self {
            Ty::I8 | Ty::U8 | Ty::Bool => 1,
            Ty::I16 | Ty::U16 => 2,
            Ty::I32 | Ty::U32 | Ty::F32 => 4,
            Ty::I64 | Ty::U64 | Ty::F64 | Ty::Ptr => 8,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, Ty::F32 | Ty::F64)
    }

    /// `v` as this type's bits, in the low bits of 64 (an integer rounded,
    /// and kept to its width; a signed one sign-extended).
    pub fn bits(self, v: f64) -> u64 {
        match self {
            Ty::F32 => u64::from((v as f32).to_bits()),
            Ty::F64 => v.to_bits(),
            Ty::Bool => u64::from(v != 0.0),
            _ => self.int_bits(v.round() as i64),
        }
    }

    /// An integer as this type's bits (a float type: the number converted).
    pub fn int_bits(self, v: i64) -> u64 {
        match self {
            Ty::I8 => v as i8 as i64 as u64,
            Ty::U8 => u64::from(v as u8),
            Ty::I16 => v as i16 as i64 as u64,
            Ty::U16 => u64::from(v as u16),
            Ty::I32 => v as i32 as i64 as u64,
            Ty::U32 => u64::from(v as u32),
            Ty::Bool => u64::from(v != 0),
            Ty::F32 | Ty::F64 => self.bits(v as f64),
            Ty::I64 | Ty::U64 | Ty::Ptr => v as u64,
        }
    }

    /// Bits of this type (as [`Ty::bits`] makes them) as a number to show.
    pub fn number(self, bits: u64) -> f64 {
        match self {
            Ty::F32 => f64::from(f32::from_bits(bits as u32)),
            Ty::F64 => f64::from_bits(bits),
            Ty::I8 => f64::from(bits as i8),
            Ty::I16 => f64::from(bits as i16),
            Ty::I32 => f64::from(bits as i32),
            Ty::I64 => bits as i64 as f64,
            Ty::U8 | Ty::Bool => f64::from(bits as u8),
            Ty::U16 => f64::from(bits as u16),
            Ty::U32 => f64::from(bits as u32),
            Ty::U64 | Ty::Ptr => bits as f64,
        }
    }

    /// Memory read as this type: its bytes, little-endian, as bits (a
    /// signed type sign-extended).
    pub fn read_le(self, bytes: &[u8]) -> u64 {
        let mut b = [0u8; 8];
        b[..bytes.len().min(8)].copy_from_slice(&bytes[..bytes.len().min(8)]);
        let raw = u64::from_le_bytes(b);
        match self {
            Ty::I8 => raw as i8 as i64 as u64,
            Ty::I16 => raw as i16 as i64 as u64,
            Ty::I32 => raw as i32 as i64 as u64,
            _ => raw,
        }
    }
}

/// Where a value comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum From {
    /// A number written in the spec.
    Int(i64),
    Float(f64),
    /// The item's own value: its slider, its picked item's value, whether
    /// its toggle is on (1 or 0).
    Slider,
    Pick,
    On,
    /// The typed text: the address of a NUL-terminated copy, or its
    /// `joaat` hash.
    Text,
    TextHash,
    /// The typed text's 64-bit name hash (`guest::murmur64`: models).
    TextHash64,
    /// The address of the run's scratch bytes of this name.
    Scratch(String),
    /// What a `store` op kept under this name.
    Stored(String),
    /// A position: x, y and z as f32 lanes of two slots (the fourth 0).
    Vec3(Box<[Arg; 3]>),
    /// `position` (a position's two slots) moved by the steering held
    /// (`trainer::Steer`), `speed` units a frame: forward along `facing`
    /// (a direction's x and y), right across it, and up; a position.
    Steer { position: Box<Arg>, facing: Box<[Arg; 2]>, speed: f64 },
    /// A `[[source]]` by name.
    Source(String),
    /// An address in the image: the image's base plus this offset.
    Rva(usize),
}

/// An argument, or a value written.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub ty: Ty,
    pub from: From,
    /// A pointer chain followed from the value, `ty` read at its end.
    pub at: Vec<i64>,
    /// One slot of a value of several; none: all of them.
    pub slot: Option<usize>,
    /// One four-byte lane of the value's slots, read as `ty`.
    pub lane: Option<usize>,
    /// The number changed: `value * scale + add`.
    pub scale: Option<f64>,
    pub add: Option<f64>,
}

impl Arg {
    fn plain(ty: Ty, from: From) -> Arg {
        Arg { ty, from, at: Vec::new(), slot: None, lane: None, scale: None, add: None }
    }

    /// The names of sources this argument uses (a position's too).
    pub fn sources(&self, out: &mut Vec<String>) {
        match &self.from {
            From::Source(n) => out.push(n.clone()),
            From::Vec3(c) => c.iter().for_each(|a| a.sources(out)),
            From::Steer { position, facing, .. } => {
                position.sources(out);
                facing.iter().for_each(|a| a.sources(out));
            }
            _ => {}
        }
    }

    /// Whether it is (or holds) one of the item's own values.
    fn own(&self) -> bool {
        match &self.from {
            From::Slider | From::Pick | From::On | From::Text | From::TextHash | From::TextHash64 => true,
            From::Vec3(c) => c.iter().any(Arg::own),
            _ => false,
        }
    }
}

/// A call's or native's first result must be non-zero (and, with
/// `check`, point at a value that holds `equals` under `mask`): else it is
/// tried again `retries` times, `every` frames apart, and then the run
/// fails with `fail`.
#[derive(Debug, Clone, PartialEq)]
pub struct Require {
    pub check: Option<Check>,
    pub retries: u32,
    pub every: u64,
    pub fail: String,
}

/// What a required result must point at: `ty` read at the end of the
/// chain `at` from it (or from `of`'s first slot), which under `mask` is
/// `equals`.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub of: Option<Arg>,
    pub at: Vec<i64>,
    pub ty: Ty,
    pub mask: u64,
    pub equals: u64,
}

/// An address: an offset in the image or a source's value, then a
/// pointer chain (`guest::walk`).
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub root: Root,
    pub offsets: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Root {
    Rva(usize),
    Source(String),
}

/// Bytes expected at an offset in the image.
#[derive(Debug, Clone, PartialEq)]
pub struct Verify {
    pub rva: usize,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// A title function, by its offset in the image, and its arguments.
    Call { rva: usize, args: Vec<Arg>, require: Option<Require> },
    /// A script command's handler, by its offset in the image, given its
    /// arguments' slots and `ret` result slots.
    Native { rva: usize, args: Vec<Arg>, ret: usize, require: Option<Require> },
    /// `value`, as `ty`, written at `place`.
    Write { place: Place, value: Arg },
    /// The rest of the ops run `frames` frames later.
    Wait { frames: u64 },
    /// `value`'s slots kept under `name` (`stored:<name>`), across runs.
    Store { name: String, value: Arg },
}

impl Op {
    /// The arguments it takes (a write's value, a required check's `of`).
    pub fn args(&self) -> Vec<&Arg> {
        match self {
            Op::Call { args, require, .. } | Op::Native { args, require, .. } => {
                args.iter().chain(require.as_ref().and_then(|r| r.check.as_ref()?.of.as_ref())).collect()
            }
            Op::Write { value, .. } | Op::Store { value, .. } => vec![value],
            Op::Wait { .. } => Vec::new(),
        }
    }
}

/// An item of a list: its label, its values (`pick`, `{ from = "pick",
/// slot = n }` the n-th), and its text (`text`, `text_hash`).
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub values: Vec<f64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Button,
    Toggle,
    Slider { min: f64, max: f64, step: f64, default: f64, live: bool },
    List { items: Vec<Item> },
    Text { default: String, max: usize },
    /// Values read and shown: each read, and a format with `{0}` .. `{n}`
    /// (`{0:02}` pads an integer with zeros to two digits).
    Readout { reads: Vec<Arg>, format: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub id: String,
    pub label: String,
    pub category: String,
    pub about: String,
    pub kind: Kind,
    /// Run when the item is used (a toggle's `on`).
    pub ops: Vec<Op>,
    /// A toggle's: when switched off, and every frame while on.
    pub off: Vec<Op>,
    pub hold: Vec<Op>,
    /// Run when `ops` fail (to undo what they did so far).
    pub on_fail: Vec<Op>,
    pub verify: Vec<Verify>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SourceDef {
    /// A title function's result (rax, or xmm0 for a float type).
    Call { rva: usize, args: Vec<Arg>, ty: Ty },
    /// A native's `ret` result slots.
    Native { rva: usize, args: Vec<Arg>, ret: usize },
    /// An address.
    Address(Place),
    /// What is read at an address.
    Read(Place, Ty),
    /// The first of these sources that is there.
    First(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub name: String,
    pub def: SourceDef,
    /// Zero means "not there" (no player, no waypoint): an op that needs
    /// it does not run. Default true.
    pub nonzero: bool,
    /// What the menu says when it is not there.
    pub missing: Option<String>,
    pub verify: Vec<Verify>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Spec {
    /// BLAKE3 of the build the spec is for (hex), if it says.
    pub build: Option<String>,
    pub sources: Vec<Source>,
    pub actions: Vec<Action>,
}

impl Spec {
    pub fn source(&self, name: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.name == name)
    }

    /// The categories in the order their first item comes.
    pub fn categories(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for a in &self.actions {
            if !out.contains(&a.category.as_str()) {
                out.push(&a.category);
            }
        }
        out
    }
}

/// Parses a spec. An item or source the parser cannot read is an error
/// naming it: a spec is all or nothing, so that a typo is seen at once.
pub fn parse(text: &str) -> Result<Spec, String> {
    let root = super::toml::parse(text)?;
    for key in root.keys() {
        if !["build", "source", "action"].contains(&key) {
            return Err(format!("unknown top-level key `{key}`"));
        }
    }
    let build = match root.get("build") {
        None => None,
        Some(v) => Some(v.as_str().ok_or("`build` is the BLAKE3 hex of the executable")?.to_ascii_lowercase()),
    };
    let mut spec = Spec { build, ..Spec::default() };
    for (n, s) in root.get("source").map(|v| v.tables().collect::<Vec<_>>()).unwrap_or_default().into_iter().enumerate() {
        let source = parse_source(s).map_err(|e| format!("source #{}: {e}", n + 1))?;
        if spec.sources.iter().any(|x| x.name == source.name) {
            return Err(format!("source `{}` is defined twice", source.name));
        }
        spec.sources.push(source);
    }
    for (n, a) in root.get("action").map(|v| v.tables().collect::<Vec<_>>()).unwrap_or_default().into_iter().enumerate() {
        let id = a.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| format!("#{}", n + 1));
        let action = parse_action(a, &id).map_err(|e| format!("action `{id}`: {e}"))?;
        if spec.actions.iter().any(|x| x.id == action.id) {
            return Err(format!("action `{}` is defined twice", action.id));
        }
        spec.actions.push(action);
    }
    // Names used must be sources (or the item's own values).
    let check = |arg: &Arg, what: &str| -> Result<(), String> {
        let mut names = Vec::new();
        arg.sources(&mut names);
        match names.iter().find(|n| spec.source(n).is_none()) {
            Some(name) => Err(format!("{what}: no source `{name}`")),
            None => Ok(()),
        }
    };
    let check_place = |p: &Place, what: &str| -> Result<(), String> {
        match &p.root {
            Root::Source(name) if spec.source(name).is_none() => Err(format!("{what}: no source `{name}`")),
            _ => Ok(()),
        }
    };
    for (i, s) in spec.sources.iter().enumerate() {
        let what = format!("source `{}`", s.name);
        // A source may use only the sources before it (no cycles).
        let earlier = |name: &str| spec.sources[..i].iter().any(|x| x.name == name);
        match &s.def {
            SourceDef::Call { args, .. } | SourceDef::Native { args, .. } => {
                for a in args {
                    let mut names = Vec::new();
                    a.sources(&mut names);
                    if let Some(name) = names.iter().find(|n| !earlier(n)) {
                        return Err(format!("{what}: `{name}` is not a source defined before it"));
                    }
                    if a.own() {
                        return Err(format!("{what}: a source's arguments are numbers or other sources"));
                    }
                }
            }
            SourceDef::First(names) => {
                if let Some(name) = names.iter().find(|n| !earlier(n)) {
                    return Err(format!("{what}: `{name}` is not a source defined before it"));
                }
            }
            SourceDef::Address(p) | SourceDef::Read(p, _) => {
                if let Root::Source(name) = &p.root
                    && !earlier(name)
                {
                    return Err(format!("{what}: `{name}` is not a source defined before it"));
                }
            }
        }
    }
    for a in &spec.actions {
        let what = format!("action `{}`", a.id);
        for op in a.ops.iter().chain(&a.off).chain(&a.hold).chain(&a.on_fail) {
            for arg in op.args() {
                check(arg, &what)?;
            }
            if let Op::Write { place, .. } = op {
                check_place(place, &what)?;
            }
        }
        if let Kind::Readout { reads, .. } = &a.kind {
            for arg in reads {
                check(arg, &what)?;
                if arg.own() {
                    return Err(format!("{what}: a readout reads the title, not the item's own values"));
                }
            }
        }
    }
    Ok(spec)
}

fn known(t: &Value, keys: &[&str]) -> Result<(), String> {
    for k in t.keys() {
        if !keys.contains(&k) {
            return Err(format!("unknown key `{k}`"));
        }
    }
    Ok(())
}

fn string(t: &Value, key: &str) -> Result<Option<String>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| format!("`{key}` is a string")),
    }
}

fn rva(t: &Value, key: &str) -> Result<Option<usize>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(v) => {
            let n = v.as_int().ok_or_else(|| format!("`{key}` is an integer"))?;
            // An absolute address at the image's preferred base (IDA's) is
            // taken as its offset.
            let n = if n >= 0x1_4000_0000 { n - 0x1_4000_0000 } else { n };
            usize::try_from(n).map(Some).map_err(|_| format!("`{key}` is not an offset in the image"))
        }
    }
}

fn offsets(t: &Value, key: &str) -> Result<Vec<i64>, String> {
    match t.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Int(i)) => Ok(vec![*i]),
        Some(v) => v
            .as_array()
            .ok_or_else(|| format!("`{key}` is a list of offsets"))?
            .iter()
            .map(|o| o.as_int().ok_or_else(|| format!("`{key}` holds integers")))
            .collect(),
    }
}

fn ty(t: &Value, key: &str) -> Result<Option<Ty>, String> {
    match t.get(key) {
        None => Ok(None),
        Some(v) => {
            let s = v.as_str().ok_or_else(|| format!("`{key}` is a type name"))?;
            Ty::parse(s).map(Some).ok_or_else(|| format!("`{s}` is not a type"))
        }
    }
}

/// `"48 89 5C 24 08"` (spaces optional) as bytes.
fn hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let digits: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(format!("`{s}` is not hex bytes"));
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).map_err(|_| format!("`{s}` is not hex bytes")))
        .collect()
}

/// `verify`: bytes at `rva` (`default_rva`), `{ rva, bytes }`, or a list of either.
fn verify(t: &Value, default_rva: Option<usize>) -> Result<Vec<Verify>, String> {
    let one = |v: &Value| -> Result<Verify, String> {
        match v {
            Value::Str(s) => Ok(Verify {
                rva: default_rva.ok_or("`verify` as a string checks the bytes at `rva`, which is not given")?,
                bytes: hex_bytes(s)?,
            }),
            Value::Table(_) => {
                known(v, &["rva", "bytes"])?;
                Ok(Verify {
                    rva: rva(v, "rva")?.ok_or("a `verify` table needs `rva`")?,
                    bytes: hex_bytes(&string(v, "bytes")?.ok_or("a `verify` table needs `bytes`")?)?,
                })
            }
            _ => Err("`verify` is hex bytes, `{ rva, bytes }`, or a list of them".into()),
        }
    };
    match t.get("verify") {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => a.iter().map(one).collect(),
        Some(v) => Ok(vec![one(v)?]),
    }
}

fn arg(v: &Value) -> Result<Arg, String> {
    let named = |s: &str| match s {
        "slider" => From::Slider,
        "pick" => From::Pick,
        "on" => From::On,
        "text" => From::Text,
        "text_hash" => From::TextHash,
        "text_hash64" => From::TextHash64,
        name => {
            if let Some(n) = name.strip_prefix("scratch:") {
                From::Scratch(n.to_owned())
            } else if let Some(n) = name.strip_prefix("stored:") {
                From::Stored(n.to_owned())
            } else {
                From::Source(name.to_owned())
            }
        }
    };
    match v {
        Value::Int(i) => Ok(Arg::plain(Ty::I64, From::Int(*i))),
        Value::Float(f) => Ok(Arg::plain(Ty::F32, From::Float(*f))),
        Value::Bool(b) => Ok(Arg::plain(Ty::Bool, From::Int(i64::from(*b)))),
        Value::Str(s) => {
            let from = named(s);
            let ty = match from {
                From::Slider | From::Pick => Ty::F32,
                From::On => Ty::Bool,
                From::TextHash => Ty::U32,
                From::TextHash64 => Ty::U64,
                _ => Ty::Ptr,
            };
            Ok(Arg::plain(ty, from))
        }
        Value::Table(_) if v.get("type").and_then(Value::as_str) == Some("vec3") => {
            known(v, &["type", "x", "y", "z"])?;
            let part = |k: &str| -> Result<Arg, String> {
                let mut a = arg(v.get(k).ok_or_else(|| format!("a vec3 needs `{k}`"))?)?;
                if matches!(a.from, From::Int(_)) && a.ty == Ty::I64 {
                    a.ty = Ty::F32;
                }
                Ok(a)
            };
            Ok(Arg::plain(Ty::F32, From::Vec3(Box::new([part("x")?, part("y")?, part("z")?]))))
        }
        Value::Table(_) if v.get("from").and_then(Value::as_str) == Some("steer") => {
            known(v, &["from", "type", "position", "facing", "speed"])?;
            let position = arg(v.get("position").ok_or("steering needs `position`")?)?;
            let facing = match v.get("facing").and_then(Value::as_array) {
                Some([x, y]) => [arg(x)?, arg(y)?],
                _ => return Err("steering needs `facing = [x, y]` (a direction)".into()),
            };
            let speed = v.get("speed").and_then(Value::as_num).ok_or("steering needs a number `speed`")?;
            Ok(Arg::plain(Ty::F32, From::Steer { position: Box::new(position), facing: Box::new(facing), speed }))
        }
        Value::Table(_) => {
            known(v, &["type", "value", "from", "rva", "at", "slot", "lane", "scale", "add"])?;
            let from = match (v.get("value"), v.get("from"), rva(v, "rva")?) {
                (Some(Value::Int(i)), None, None) => From::Int(*i),
                (Some(Value::Float(f)), None, None) => From::Float(*f),
                (Some(Value::Bool(b)), None, None) => From::Int(i64::from(*b)),
                (None, Some(Value::Str(s)), None) => named(s),
                (None, None, Some(r)) => From::Rva(r),
                _ => return Err("an argument table has a number `value`, a name `from` or an `rva`".into()),
            };
            let ty = ty(v, "type")?.ok_or("an argument table needs `type`")?;
            let index = |k: &str| -> Result<Option<usize>, String> {
                match v.get(k) {
                    None => Ok(None),
                    Some(s) => s.as_int().and_then(|s| usize::try_from(s).ok()).map(Some).ok_or_else(|| format!("`{k}` is an index")),
                }
            };
            let (slot, lane) = (index("slot")?, index("lane")?);
            if lane.is_some() && ty.size() > 4 {
                return Err("a lane is four bytes: its `type` is one of four bytes or fewer".into());
            }
            let number = |k: &str| -> Result<Option<f64>, String> {
                v.get(k).map(|n| n.as_num().ok_or_else(|| format!("`{k}` is a number"))).transpose()
            };
            Ok(Arg { ty, from, at: offsets(v, "at")?, slot, lane, scale: number("scale")?, add: number("add")? })
        }
        Value::Array(_) => Err("an argument is a number, a name or a table".into()),
    }
}

fn args(t: &Value) -> Result<Vec<Arg>, String> {
    let list = match t.get("args") {
        None => return Ok(Vec::new()),
        Some(v) => v.as_array().ok_or("`args` is a list")?,
    };
    if list.len() > super::ARG_SLOTS {
        return Err(format!("at most {} arguments", super::ARG_SLOTS));
    }
    list.iter().map(arg).collect()
}

/// `rva` or `from` (a source), then `offsets`.
fn place(t: &Value) -> Result<Place, String> {
    let root = match (rva(t, "rva")?, string(t, "from")?) {
        (Some(r), None) => Root::Rva(r),
        (None, Some(s)) => Root::Source(s),
        _ => return Err("a place is `rva` or `from` (a source), and `offsets`".into()),
    };
    Ok(Place { root, offsets: offsets(t, "offsets")? })
}

/// An op written as a table (`op = "call"` or `"write"`), or inline in an
/// item (`kind` naming it). Its verification goes to `checks`.
fn op(t: &Value, how: How, checks: &mut Vec<Verify>) -> Result<Op, String> {
    if how != How::Write {
        let r = rva(t, "rva")?.ok_or("a call needs `rva`")?;
        let mut v = verify(t, Some(r))?;
        if !v.iter().any(|v| v.rva == r) {
            return Err(format!("the call of {r:#x} needs `verify` (the bytes at its start)"));
        }
        checks.append(&mut v);
        let require = require(t)?;
        if how == How::Native {
            let ret = ret(t)?;
            if require.is_some() && ret == 0 {
                return Err("`require` checks a native's first result: it needs `ret`".into());
            }
            return Ok(Op::Native { rva: r, args: args(t)?, ret, require });
        }
        Ok(Op::Call { rva: r, args: args(t)?, require })
    } else {
        let place = place(t)?;
        let default_rva = match place.root {
            Root::Rva(r) => Some(r),
            Root::Source(_) => None,
        };
        checks.append(&mut verify(t, default_rva)?);
        let ty = ty(t, "type")?.ok_or("a write needs `type`")?;
        let mut value = arg(t.get("value").ok_or("a write needs `value`")?)?;
        if !matches!(t.get("value"), Some(Value::Table(_))) {
            value.ty = ty;
        }
        Ok(Op::Write { place, value })
    }
}

/// What an op does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Call,
    Native,
    Write,
}

fn how(s: &str) -> Option<How> {
    Some(match s {
        "call" => How::Call,
        "native" => How::Native,
        "write" => How::Write,
        _ => return None,
    })
}

/// `require = true`, with `retries` (default 0), `every` (frames, default
/// 1) and `fail` (what the menu says).
fn require(t: &Value) -> Result<Option<Require>, String> {
    let check = match t.get("require") {
        Some(c @ Value::Table(_)) => {
            known(c, &["of", "at", "type", "mask", "equals"])?;
            let int = |k: &str, d: Option<i64>| -> Result<u64, String> {
                c.get(k).and_then(Value::as_int).or(d).map(|n| n as u64).ok_or_else(|| format!("`require` needs an integer `{k}`"))
            };
            Some(Check {
                of: c.get("of").map(arg).transpose()?,
                at: offsets(c, "at")?,
                ty: ty(c, "type")?.unwrap_or(Ty::U8),
                mask: int("mask", Some(-1))?,
                equals: int("equals", None)?,
            })
        }
        _ => None,
    };
    if check.is_none() && !t.get("require").and_then(Value::as_bool).unwrap_or(false) {
        if t.get("retries").is_some() || t.get("every").is_some() || t.get("fail").is_some() {
            return Err("`retries`, `every` and `fail` go with `require = true`".into());
        }
        return Ok(None);
    }
    let count = |k: &str, d: i64| -> Result<i64, String> {
        match t.get(k) {
            None => Ok(d),
            Some(v) => v.as_int().filter(|&n| n >= 0).ok_or_else(|| format!("`{k}` is a count")),
        }
    };
    Ok(Some(Require {
        check,
        retries: count("retries", 0)? as u32,
        every: count("every", 1)?.max(1) as u64,
        fail: string(t, "fail")?.unwrap_or_else(|| "the game said no".to_owned()),
    }))
}

/// A native's result slots (`ret`, default 0).
fn ret(t: &Value) -> Result<usize, String> {
    match t.get("ret") {
        None => Ok(0),
        Some(v) => v
            .as_int()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= super::RET_SLOTS)
            .ok_or_else(|| format!("`ret` is a count of result slots, at most {}", super::RET_SLOTS)),
    }
}

fn ops(t: &Value, key: &str, checks: &mut Vec<Verify>) -> Result<Vec<Op>, String> {
    let Some(list) = t.get(key) else {
        return Ok(Vec::new());
    };
    let list = list.as_array().ok_or_else(|| format!("`{key}` is a list of ops"))?;
    // Ops run once may wait and retry; the others run within one frame.
    let once = matches!(key, "ops" | "on");
    list.iter()
        .map(|o| {
            match string(o, "op")?.as_deref() {
                Some("wait") => {
                    known(o, &["op", "frames"])?;
                    if !once {
                        return Err(format!("`{key}` runs in one frame: no `wait`"));
                    }
                    let frames = o.get("frames").and_then(Value::as_int).filter(|&n| n > 0).ok_or("a wait needs `frames`")?;
                    return Ok(Op::Wait { frames: frames as u64 });
                }
                Some("store") => {
                    known(o, &["op", "name", "value"])?;
                    let name = string(o, "name")?.ok_or("a store needs `name`")?;
                    return Ok(Op::Store { name, value: arg(o.get("value").ok_or("a store needs `value`")?)? });
                }
                _ => {}
            }
            known(o, &["op", "rva", "from", "offsets", "args", "ret", "type", "value", "verify", "require", "retries", "every", "fail"])?;
            let Some(h) = string(o, "op")?.as_deref().and_then(how) else {
                return Err(format!("each of `{key}` has `op` = `call`, `native`, `write`, `wait` or `store`"));
            };
            if h != How::Write {
                known(o, &["op", "rva", "args", "ret", "verify", "require", "retries", "every", "fail"])?;
            }
            let op = op(o, h, checks)?;
            let retries = match &op {
                Op::Call { require: Some(r), .. } | Op::Native { require: Some(r), .. } => r.retries,
                _ => 0,
            };
            if !once && retries > 0 {
                return Err(format!("`{key}` runs in one frame: no `retries`"));
            }
            Ok(op)
        })
        .collect()
}

fn parse_action(a: &Value, id: &str) -> Result<Action, String> {
    known(
        a,
        &[
            "id", "label", "category", "about", "kind", "op", "rva", "from", "offsets", "args", "ret", "type", "value", "verify",
            "ops", "on", "off", "hold", "on_fail", "min", "max", "step", "default", "live", "items", "reads", "format",
            "require", "retries", "every", "fail",
        ],
    )?;
    let kind_name = string(a, "kind")?.ok_or("`kind` is missing")?;
    let mut checks = Vec::new();
    // The one op written inline in the item, if it has one: a call (`rva`
    // and `args`) or a write (`type` and `value` too), as `op` says, else
    // as the kind does.
    let inline = |checks: &mut Vec<Verify>| -> Result<Vec<Op>, String> {
        if a.get("rva").is_none() && a.get("from").is_none() {
            return Ok(Vec::new());
        }
        let h = match (string(a, "op")?.as_deref(), kind_name.as_str()) {
            (Some(o), _) => how(o).ok_or_else(|| format!("`op` is `call`, `native` or `write`, not `{o}`"))?,
            (None, "write") => How::Write,
            (None, "native") => How::Native,
            (None, _) if a.get("value").is_some() => How::Write,
            (None, _) => How::Call,
        };
        Ok(vec![op(a, h, checks)?])
    };
    let mut main = inline(&mut checks)?;
    // Without an inline op, `verify` is the item's own: tables with `rva`.
    if main.is_empty() {
        checks.append(&mut verify(a, None)?);
    }
    let listed_ops = ops(a, "ops", &mut checks)?;
    let listed_on = ops(a, "on", &mut checks)?;
    if !main.is_empty() && !(listed_ops.is_empty() && listed_on.is_empty()) {
        return Err("give the op inline or as `ops`/`on`, not both".into());
    }
    main.extend(listed_ops);
    main.extend(listed_on);
    let off = ops(a, "off", &mut checks)?;
    let hold = ops(a, "hold", &mut checks)?;
    let on_fail = ops(a, "on_fail", &mut checks)?;
    let num = |k: &str, d: f64| -> Result<f64, String> {
        match a.get(k) {
            None => Ok(d),
            Some(v) => v.as_num().ok_or_else(|| format!("`{k}` is a number")),
        }
    };
    let kind = match kind_name.as_str() {
        "call" | "native" | "write" | "button" => Kind::Button,
        "toggle" => Kind::Toggle,
        "slider" => {
            let (min, max) = (num("min", 0.0)?, num("max", 100.0)?);
            if min >= max {
                return Err("`min` is below `max`".into());
            }
            let step = num("step", 1.0)?;
            if step <= 0.0 {
                return Err("`step` is above 0".into());
            }
            Kind::Slider {
                min,
                max,
                step,
                default: num("default", min)?.clamp(min, max),
                live: a.get("live").and_then(Value::as_bool).unwrap_or(false),
            }
        }
        "list" => {
            let items = a.get("items").and_then(Value::as_array).ok_or("a list needs `items`")?;
            let items = items
                .iter()
                .enumerate()
                .map(|(i, it)| match it {
                    Value::Str(s) => Ok(Item { label: s.clone(), values: vec![i as f64], text: s.clone() }),
                    Value::Table(_) => {
                        known(it, &["label", "value", "values", "text"])?;
                        let label = string(it, "label")?.ok_or("an item needs `label`")?;
                        let values = match (it.get("value"), it.get("values")) {
                            (Some(v), None) => vec![v.as_num().ok_or("an item's `value` is a number")?],
                            (None, Some(v)) => v
                                .as_array()
                                .ok_or("an item's `values` is a list of numbers")?
                                .iter()
                                .map(|n| n.as_num().ok_or("an item's `values` is a list of numbers"))
                                .collect::<Result<Vec<f64>, &str>>()?,
                            (None, None) => vec![i as f64],
                            (Some(_), Some(_)) => return Err("an item has `value` or `values`".to_owned()),
                        };
                        if values.is_empty() {
                            return Err("an item's `values` is empty".to_owned());
                        }
                        let text = string(it, "text")?.unwrap_or_else(|| label.clone());
                        Ok(Item { label, values, text })
                    }
                    _ => Err("`items` holds labels or `{ label, value, text }`".to_owned()),
                })
                .collect::<Result<Vec<_>, String>>()?;
            if items.is_empty() {
                return Err("`items` is empty".into());
            }
            Kind::List { items }
        }
        "text" => Kind::Text {
            default: match a.get("default") {
                None => String::new(),
                Some(v) => v.as_str().ok_or("a text's `default` is a string")?.to_owned(),
            },
            max: num("max", 32.0)? as usize,
        },
        "readout" => {
            let reads = a.get("reads").and_then(Value::as_array).ok_or("a readout needs `reads`")?;
            // Each read an argument table; `rva` with `offsets` (a place) is
            // read too, at the chain's end.
            let reads = reads
                .iter()
                .map(|r| {
                    known(r, &["rva", "from", "offsets", "at", "slot", "lane", "type", "scale", "add", "verify"])?;
                    if let Some(rv) = rva(r, "rva")? {
                        checks.append(&mut verify(r, Some(rv))?);
                        let mut at = offsets(r, "offsets")?;
                        if at.is_empty() {
                            at.push(0);
                        }
                        let ty = ty(r, "type")?.ok_or("a read needs `type`")?;
                        return Ok(Arg { at, ..Arg::plain(ty, From::Rva(rv)) });
                    }
                    checks.append(&mut verify(r, None)?);
                    let Value::Table(t) = r else { return Err("a read is a table".to_owned()) };
                    let t = Value::Table(t.iter().filter(|(k, _)| k != "verify").cloned().collect());
                    arg(&t)
                })
                .collect::<Result<Vec<_>, String>>()?;
            Kind::Readout { reads, format: string(a, "format")?.unwrap_or_else(|| "{0}".into()) }
        }
        k => return Err(format!("`{k}` is not a kind (call, native, write, button, toggle, slider, list, text, readout)")),
    };
    match kind {
        Kind::Readout { .. } if !main.is_empty() => return Err("a readout runs no ops".into()),
        Kind::Readout { .. } => {}
        Kind::Toggle if main.is_empty() && off.is_empty() && hold.is_empty() => {
            return Err("a toggle needs `on`, `off` or `hold`".into());
        }
        Kind::Toggle => {}
        _ if main.is_empty() => return Err("nothing to run: no op".into()),
        _ if !off.is_empty() || !hold.is_empty() => return Err("only a toggle has `off` and `hold`".into()),
        _ if main.iter().all(|o| matches!(o, Op::Wait { .. })) => {
            return Err("nothing to run: only `wait`".into());
        }
        _ => {}
    }
    let mut unique: Vec<Verify> = Vec::new();
    for v in checks {
        if !unique.contains(&v) {
            unique.push(v);
        }
    }
    let checks = unique;
    Ok(Action {
        id: id.to_owned(),
        label: string(a, "label")?.unwrap_or_else(|| id.to_owned()),
        category: string(a, "category")?.unwrap_or_else(|| "Misc".to_owned()),
        about: string(a, "about")?.unwrap_or_default(),
        kind,
        ops: main,
        off,
        hold,
        on_fail,
        verify: checks,
    })
}

fn parse_source(s: &Value) -> Result<Source, String> {
    known(s, &["name", "kind", "rva", "from", "offsets", "args", "ret", "type", "nonzero", "missing", "of", "verify"])?;
    let name = string(s, "name")?.ok_or("`name` is missing")?;
    if ["slider", "pick", "on", "text", "text_hash", "text_hash64", "steer"].contains(&name.as_str()) || name.contains(':') {
        return Err(format!("`{name}` is a reserved name"));
    }
    let kind = string(s, "kind")?.ok_or("`kind` is missing (call, native, address or read)")?;
    let checks;
    let def = match kind.as_str() {
        "call" | "native" => {
            let r = rva(s, "rva")?.ok_or("a call needs `rva`")?;
            checks = verify(s, Some(r))?;
            if !checks.iter().any(|v| v.rva == r) {
                return Err(format!("the call of {r:#x} needs `verify` (the bytes at its start)"));
            }
            if kind == "native" {
                let ret = ret(s)?;
                if ret == 0 {
                    return Err("a native source needs `ret` (its result slots)".into());
                }
                SourceDef::Native { rva: r, args: args(s)?, ret }
            } else {
                SourceDef::Call { rva: r, args: args(s)?, ty: ty(s, "type")?.unwrap_or(Ty::Ptr) }
            }
        }
        "address" | "read" => {
            let p = place(s)?;
            let default_rva = match p.root {
                Root::Rva(r) => Some(r),
                Root::Source(_) => None,
            };
            checks = verify(s, default_rva)?;
            if kind == "address" {
                SourceDef::Address(p)
            } else {
                SourceDef::Read(p, ty(s, "type")?.ok_or("a read needs `type`")?)
            }
        }
        "first" => {
            checks = Vec::new();
            let of = s.get("of").and_then(Value::as_array).ok_or("a `first` source needs `of` (source names)")?;
            let names = of
                .iter()
                .map(|n| n.as_str().map(str::to_owned).ok_or("`of` holds source names"))
                .collect::<Result<Vec<String>, &str>>()?;
            if names.is_empty() {
                return Err("`of` is empty".into());
            }
            SourceDef::First(names)
        }
        k => return Err(format!("`{k}` is not a source kind (call, native, address, read, first)")),
    };
    Ok(Source {
        name,
        def,
        nonzero: s.get("nonzero").and_then(Value::as_bool).unwrap_or(true),
        missing: string(s, "missing")?,
        verify: checks,
    })
}

#[cfg(test)]
mod tests {
    use super::{From, Kind, Op, Root, Ty, parse};

    #[test]
    fn the_default_spec_parses() {
        let spec = parse(super::super::DEFAULT_SPEC).unwrap();
        assert!(!spec.actions.is_empty());
        for a in &spec.actions {
            assert!(!a.verify.is_empty() || matches!(a.kind, Kind::Readout { .. }), "{} verifies nothing", a.id);
        }
    }

    #[test]
    fn kinds_ops_sources_and_args_are_read() {
        let text = r#"
build = "B99F"
[[source]]
name = "player"
kind = "call"
rva = 0x140000010
verify = "48 83 EC 28"

[[source]]
name = "health"
kind = "address"
from = "player"
offsets = [0x8, 0x280]

[[action]]
id = "hour"
label = "Hour"
category = "World"
kind = "slider"
min = 0
max = 23
rva = 0x1AB9B20
args = [{ type = "u32", from = "slider" }, 0, 0]
verify = "56 57 53"

[[action]]
id = "god"
category = "Player"
kind = "toggle"
hold = [{ op = "write", from = "health", type = "f32", value = 200.0 }]
off = [{ op = "call", rva = 0x20, args = ["player", true], verify = "C3" }]
"#;
        let spec = parse(text).unwrap();
        assert_eq!(spec.build.as_deref(), Some("b99f"));
        assert_eq!(spec.categories(), ["World", "Player"]);
        let hour = &spec.actions[0];
        let Kind::Slider { min, max, .. } = hour.kind else { panic!() };
        assert_eq!((min, max), (0.0, 23.0));
        let Op::Call { rva, args, .. } = &hour.ops[0] else { panic!() };
        assert_eq!(*rva, 0x1AB9B20);
        assert_eq!((args[0].ty, &args[0].from), (Ty::U32, &From::Slider));
        assert_eq!(hour.verify[0].bytes, [0x56, 0x57, 0x53]);
        let god = &spec.actions[1];
        let Op::Write { place, value } = &god.hold[0] else { panic!() };
        assert_eq!(place.root, Root::Source("health".into()));
        assert_eq!((value.ty, &value.from), (Ty::F32, &From::Float(200.0)));
        let Op::Call { args, .. } = &god.off[0] else { panic!() };
        assert_eq!(args[0].from, From::Source("player".into()));
        assert_eq!(args[1].ty, Ty::Bool);
        // An absolute address is taken as its offset.
        assert_eq!(spec.sources[0].verify[0].rva, 0x10);
    }

    #[test]
    fn mistakes_are_refused_with_their_item() {
        let call_without_verify = "[[action]]\nid = \"x\"\nkind = \"call\"\nrva = 0x10\n";
        assert!(parse(call_without_verify).unwrap_err().contains("`x`"));
        let unknown_source = "[[action]]\nid = \"y\"\nkind = \"call\"\nrva = 0x10\nverify = \"C3\"\nargs = [\"nobody\"]\n";
        assert!(parse(unknown_source).unwrap_err().contains("nobody"));
        let typo = "[[action]]\nid = \"z\"\nkind = \"call\"\nrva = 0x10\nverify = \"C3\"\nargz = []\n";
        assert!(parse(typo).unwrap_err().contains("argz"));
        assert!(parse("[[action]]\nid = \"w\"\nkind = \"slider\"\n").is_err());
    }

    #[test]
    fn values_become_the_bits_of_their_type() {
        assert_eq!(Ty::I32.bits(-1.0), u64::MAX);
        assert_eq!(Ty::U32.bits(-1.0), 0xFFFF_FFFF);
        assert_eq!(Ty::F32.bits(1.0), u64::from(1.0f32.to_bits()));
        assert_eq!(Ty::U8.int_bits(0x1FF), 0xFF);
        assert_eq!(Ty::I16.read_le(&[0xFF, 0xFF]), u64::MAX);
        assert_eq!(Ty::I32.number(u64::MAX), -1.0);
    }
}
