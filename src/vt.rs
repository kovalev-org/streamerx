//! JUCE `ValueTree` / `var` binary serialisation.
//!
//! The Streamer X speaks JUCE's own stream format verbatim, so this module is a
//! direct port of `ValueTree::writeToStream` and `var::writeToStream`.
//!
//! ```text
//! compressedInt := u8 nBytes (bit7 = negative), then nBytes little-endian
//! string        := UTF-8 bytes, NUL terminated (no length prefix)
//! var           := compressedInt nBytes, u8 type, data[nBytes-1]
//!                    0 bytes -> void
//!                    1 = int32, 2 = bool true, 3 = bool false, 4 = double,
//!                    5 = string, 6 = int64, 7 = array, 8 = binary
//! tree          := string type, compressedInt nProps, {string, var}*,
//!                  compressedInt nChildren, tree*
//! ```

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Void,
    Int(i32),
    Bool(bool),
    Double(f64),
    Str(String),
    Int64(i64),
    Array(Vec<u8>),
    Binary(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub name: String,
    pub props: Vec<(String, Value)>,
    pub children: Vec<Node>,
}

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "valuetree: {}", self.0)
    }
}
impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------- decoding

pub struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn need(&self, n: usize) -> Result<()> {
        if self.pos + n > self.buf.len() {
            return Err(Error(format!(
                "short read: want {n} at {} of {}",
                self.pos,
                self.buf.len()
            )));
        }
        Ok(())
    }

    fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn compressed_int(&mut self) -> Result<i32> {
        let size = self.u8()?;
        let n = (size & 0x7f) as usize;
        if n > 4 {
            return Err(Error(format!("compressed int too wide: {n}")));
        }
        let mut raw = [0u8; 4];
        raw[..n].copy_from_slice(self.take(n)?);
        let v = u32::from_le_bytes(raw) as i32;
        Ok(if size & 0x80 != 0 { -v } else { v })
    }

    pub fn string(&mut self) -> Result<String> {
        let end = self.buf[self.pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| Error("unterminated string".into()))?;
        let s = String::from_utf8_lossy(&self.buf[self.pos..self.pos + end]).into_owned();
        self.pos += end + 1;
        Ok(s)
    }

    pub fn value(&mut self) -> Result<Value> {
        let n = self.compressed_int()?;
        if n <= 0 {
            return Ok(Value::Void);
        }
        let ty = self.u8()?;
        let data = self.take(n as usize - 1)?;
        Ok(match ty {
            1 => Value::Int(i32::from_le_bytes(
                data.try_into().map_err(|_| Error("bad int32".into()))?,
            )),
            2 => Value::Bool(true),
            3 => Value::Bool(false),
            4 => Value::Double(f64::from_le_bytes(
                data.try_into().map_err(|_| Error("bad double".into()))?,
            )),
            5 => Value::Str(
                String::from_utf8_lossy(data.strip_suffix(&[0]).unwrap_or(data)).into_owned(),
            ),
            6 => Value::Int64(i64::from_le_bytes(
                data.try_into().map_err(|_| Error("bad int64".into()))?,
            )),
            7 => Value::Array(data.to_vec()),
            8 => Value::Binary(data.to_vec()),
            other => return Err(Error(format!("unknown var type {other}"))),
        })
    }

    pub fn tree(&mut self) -> Result<Node> {
        let name = self.string()?;
        let nprops = self.compressed_int()?;
        let mut props = Vec::with_capacity(nprops.max(0) as usize);
        for _ in 0..nprops.max(0) {
            let k = self.string()?;
            let v = self.value()?;
            props.push((k, v));
        }
        let nkids = self.compressed_int()?;
        let mut children = Vec::with_capacity(nkids.max(0) as usize);
        for _ in 0..nkids.max(0) {
            children.push(self.tree()?);
        }
        Ok(Node {
            name,
            props,
            children,
        })
    }
}

// ---------------------------------------------------------------- encoding

pub fn put_compressed_int(out: &mut Vec<u8>, v: i32) {
    let neg = v < 0;
    let mut un = v.unsigned_abs();
    let mut bytes = [0u8; 4];
    let mut n = 0;
    while un > 0 {
        bytes[n] = (un & 0xff) as u8;
        un >>= 8;
        n += 1;
    }
    out.push(n as u8 | if neg { 0x80 } else { 0 });
    out.extend_from_slice(&bytes[..n]);
}

/// Serialise a whole tree, mirroring [`Reader::tree`] exactly.
///
/// This is the tail of a [`MSG_ADD_CHILD`] message — the only place the host
/// ever sends a whole subtree rather than one property.
/// `put_tree_is_the_decoder_run_backwards` pins encoder and decoder together
/// against a real device dump.
///
/// [`MSG_ADD_CHILD`]: crate::MSG_ADD_CHILD
pub fn put_tree(out: &mut Vec<u8>, n: &Node) {
    put_string(out, &n.name);
    put_compressed_int(out, n.props.len() as i32);
    for (k, v) in &n.props {
        put_string(out, k);
        put_value(out, v);
    }
    put_compressed_int(out, n.children.len() as i32);
    for c in &n.children {
        put_tree(out, c);
    }
}

pub fn put_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

pub fn put_value(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Void => put_compressed_int(out, 0),
        Value::Int(i) => {
            put_compressed_int(out, 5);
            out.push(1);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Value::Bool(b) => {
            put_compressed_int(out, 1);
            out.push(if *b { 2 } else { 3 });
        }
        Value::Double(d) => {
            put_compressed_int(out, 9);
            out.push(4);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Value::Str(s) => {
            put_compressed_int(out, s.len() as i32 + 2);
            out.push(5);
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        Value::Int64(i) => {
            put_compressed_int(out, 9);
            out.push(6);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Value::Array(d) => {
            put_compressed_int(out, d.len() as i32 + 1);
            out.push(7);
            out.extend_from_slice(d);
        }
        Value::Binary(d) => {
            put_compressed_int(out, d.len() as i32 + 1);
            out.push(8);
            out.extend_from_slice(d);
        }
    }
}

// ---------------------------------------------------------------- helpers

impl Value {
    pub fn to_json(&self) -> String {
        match self {
            Value::Void => "null".into(),
            Value::Int(i) => i.to_string(),
            Value::Int64(i) => i.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Double(d) => {
                if d.is_finite() {
                    format!("{d}")
                } else {
                    "null".into()
                }
            }
            Value::Str(s) => json_str(s),
            Value::Array(d) | Value::Binary(d) => json_str(&hex(d)),
        }
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// One step of a path. The wire protocol only speaks child indices, and those
/// shift whenever the tree gains or loses a child — root child counts of 222,
/// 233 and 240 have all been seen on one device — so a path may also name a
/// node symbolically and be resolved against the tree you just read.
///
/// Three forms:
///
/// * [`Seg::Index`] — a raw child index, written `183`. Valid only for the
///   session it was read from. Quoting one as dated evidence ("raw 196 in
///   a 233-child tree") is fine and often
///   necessary; keeping one as an address is not.
/// * [`Seg::Table`] — `TYPE{n}`, row *n* of that type's table: the nth child
///   of that type in document order. The form to write.
/// * [`Seg::Nth`] — `TYPE[n]`, the same child. The two spellings once meant
///   different rules, because [`Node::table`] used to subtract a block of
///   children it took for the vendor app's insertions. That model is disproved
///   and nothing is subtracted now, so `MIX[70]` and `MIX{70}` resolve alike.
///   Kept so old notes still parse; write `{n}`.
///
/// MEASURED, on a device
/// dumped straight after a power cycle): a table is simply every child of its
/// type in document order, and it is frequently *not* one unbroken run of
/// siblings. `MIX`'s 120 rows are raw 49 plus 74..=192; `EFFECTS_PARAMETERS`'s
/// 11 are raw 38..=45 plus 62..=64. There is nothing in the gap to skip — the
/// lone `MIX` at raw 49 is a full six-property row, identical in shape to raw
/// 74. So rows are counted, never spanned: neither "the longest contiguous run
/// of the type" nor "every node of the type minus an insertion" names the right
/// child.
///
/// MEASURED 2026-08-21: the splits are the **vendor app's** doing, not the
/// device's layout. A factory-reset device has no split tables at all — all 39
/// types sit in single unbroken runs. The app wedges sixteen children in at raw
/// 46..=61, of which eleven are duplicated singletons and five are `TYPE{0}` of
/// `MIX`, `STREAMERXSTREAMMIX`, `MIXMINUSES`, `SIPCALLSLOTS` and `SOUNDPADS`,
/// which is exactly why the block cannot be skipped. Counting in document order
/// gives the same answer in both trees, so only the explanation changes.
#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Index(usize),
    Nth(String, usize),
    Table(String, usize),
}

impl Seg {
    /// Parse `183`, `STREAMERXSTREAMMIX[4]` or `MIX{70}`.
    pub fn parse(s: &str) -> Result<Seg> {
        for (open, close, table) in [('{', '}', true), ('[', ']', false)] {
            let Some(o) = s.find(open) else { continue };
            let c = s
                .rfind(close)
                .ok_or_else(|| Error(format!("missing {close} in {s:?}")))?;
            // The subscript has to close the segment. Anything after it means
            // a double subscript or a mismatched pair such as `MIX{7]`, and
            // silently accepting either would address the wrong node.
            if c + 1 != s.len() || c <= o {
                return Err(Error(format!("malformed segment {s:?}")));
            }
            let name = &s[..o];
            if name.is_empty() {
                return Err(Error(format!("missing node type in {s:?}")));
            }
            if name.contains(['[', ']', '{', '}']) {
                return Err(Error(format!("malformed segment {s:?}")));
            }
            let n = s[o + 1..c]
                .parse::<usize>()
                .map_err(|_| Error(format!("bad ordinal in {s:?}")))?;
            let name = name.to_string();
            return Ok(if table {
                Seg::Table(name, n)
            } else {
                Seg::Nth(name, n)
            });
        }
        s.parse::<usize>()
            .map(Seg::Index)
            .map_err(|_| Error(format!("bad path element {s:?}")))
    }
}

impl fmt::Display for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Seg::Index(i) => write!(f, "{i}"),
            Seg::Nth(t, n) => write!(f, "{t}[{n}]"),
            Seg::Table(t, n) => write!(f, "{t}{{{n}}}"),
        }
    }
}

impl Node {
    /// Turn a symbolic path into the concrete child indices the wire uses.
    pub fn resolve(&self, segs: &[Seg]) -> Result<Vec<usize>> {
        let mut node = self;
        let mut out = Vec::with_capacity(segs.len());
        for seg in segs {
            let idx = match seg {
                Seg::Index(i) => *i,
                Seg::Nth(name, n) => node
                    .children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| &c.name == name)
                    .map(|(i, _)| i)
                    .nth(*n)
                    .ok_or_else(|| Error(format!("no {name}[{n}] under {:?}", node.name)))?,
                Seg::Table(name, n) => {
                    let rows = node.table(name);
                    *rows.get(*n).ok_or_else(|| {
                        Error(format!(
                            "no {name}{{{n}}} under {:?}: the table has {} rows",
                            node.name,
                            rows.len()
                        ))
                    })?
                }
            };
            node = node
                .children
                .get(idx)
                .ok_or_else(|| Error(format!("no child {idx} under {:?}", node.name)))?;
            out.push(idx);
        }
        Ok(out)
    }

    /// Raw child indices of one table: **every** child of that type, in
    /// document order. Nothing is skipped. Empty when the type does not occur.
    ///
    /// This is the addressing base for every table on the device, and the whole
    /// of the rule — row *n* of a table is the nth child of that type. MEASURED
    /// on a power-cycled device, 233 root children:
    /// with a 440 Hz tone playing to the Streamer X's USB sink and all twelve
    /// stream sends at 0.71, zeroing `STREAMERXSTREAMMIX{4}` — raw 196 — dropped
    /// the captured level by 29.89 dB, and zeroing each of the other eleven rows
    /// moved it by −0.02 dB. Row 4 is `CHANNEL{4}`, whose `channelInputSource`
    /// is 7, the host PC. Both the row rule and the vendor app's channel labels
    /// follow from that one experiment.
    ///
    /// A table is often *not* one unbroken run of siblings, and the gaps hold
    /// nothing of the table's own type: `MIX`'s 120 rows are raw 49 plus
    /// 74..=192, `STREAMERXSTREAMMIX`'s 12 are raw 48 plus 193..=203, and
    /// `EFFECTS_PARAMETERS`'s 11 are raw 38..=45 plus 62..=64 (all MEASURED,
    /// same dump). So neither "the longest contiguous run of the type" nor
    /// "every node of the type minus an insertion block" is the table. Both
    /// have been tried here and both mis-addressed the device: the run rule
    /// truncated `EFFECTS_PARAMETERS` to 8 of 11 rows, and the insertion rule
    /// dropped raw 48 and 49 and so reported the host PC's send at raw 197,
    /// one past the raw 196 that measurably silences it.
    ///
    /// Row *n* names the same row in any tree with the pristine row counts. In
    /// a tree that has grown a child it does not — see [`Node::table_anomaly`].
    pub fn table(&self, type_name: &str) -> Vec<usize> {
        self.children
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name == type_name)
            .map(|(i, _)| i)
            .collect()
    }

    /// Row counts of a power-cycled Streamer X, used to detect the mutated
    /// state. MEASURED on a 233-child tree
    /// (233 root children); firmware 1.2.1.
    pub const EXPECTED_ROWS: &'static [(&'static str, usize)] = &[
        ("MIX", 120),
        ("STREAMERXSTREAMMIX", 12),
        ("INPUTSOURCE", 12),
        ("MIXMINUSES", 10),
        ("EFFECTS_PARAMETERS", 11),
        ("CHANNEL", 10),
        // Added 2026-08-21. Both widen in the 240-child tree and neither was
        // checked. SOUNDPADS is the one that bites: there its row 0 is an EMPTY
        // node at raw 63 and the eight real pads are row 1 at raw 230, so
        // `SOUNDPADS{0}/PAD{5}` — a path this project's own README uses —
        // resolves into nothing.
        ("SOUNDPADS", 1),
        ("SIPCALLSLOTS", 3),
    ];

    /// `Some((found, expected))` when a table's row count does not match a
    /// factory-reset device — the one check worth running before writing.
    ///
    /// MEASURED: root child counts of 221, 222, 233 and 240 have all been seen
    /// on this device, and the widths above hold in the first three. The tree
    /// grows two different ways and only one of them moves a row:
    ///
    /// * **221 -> 233 is harmless.** Every extra child is a second copy of an
    ///   auxiliary singleton — `BUILD`, `CURRENTSHOW`, `FXPRESETS`,
    ///   `PADRECORDER`, `RADIO`, `RADIORX`, `SHOWCONTROL`, `SHOWS`,
    ///   `SIPADVANCED`, `SIPCALLING`, `SIPPHONEBOOKARRAY`, all RØDECaster Pro
    ///   features the Streamer X does not have. Not one of them is a row of any
    ///   table above, so every table keeps its width and every row keeps its
    ///   number. MEASURED by factory-resetting the device (221) and diffing
    ///   against the 233-child tree it had before.
    /// * **233 -> 240 does move rows.** Seven tables gained one row each:
    ///   `MIX` 121, `STREAMERXSTREAMMIX` 13, `INPUTSOURCE` 13, `MIXMINUSES` 11,
    ///   `EFFECTS_PARAMETERS` 12, `SIPCALLSLOTS` 4 and `SOUNDPADS` 2 — seven
    ///   types, seven children, 233 + 7 = 240. The host PC's stream send sat at
    ///   document position 5 there against 4 on a factory device, and
    ///   `SOUNDPADS{0}` was an empty node. This is the state the check is for.
    ///
    /// A width that matches is therefore a stronger result than it used to be:
    /// it says the rows are where they belong whatever the root child count is.
    ///
    /// Practical rule: power-cycle the device before writing to it, and check
    /// the row counts against the pristine ones first.
    pub fn table_anomaly(&self, type_name: &str) -> Option<(usize, usize)> {
        let expected = Self::EXPECTED_ROWS
            .iter()
            .find(|(t, _)| *t == type_name)
            .map(|(_, n)| *n)?;
        let found = self.table(type_name).len();
        (found != expected).then_some((found, expected))
    }

    /// Ordinal of this child among its same-typed siblings, e.g. `MIX` #7.
    ///
    /// This is also the child's **row number**, because a table is every child
    /// of its type and nothing is excluded. `table_index_of` used to exist
    /// alongside it for the days when rows were counted with a supposed
    /// insertion block subtracted and the two answers differed; that model is
    /// disproved and the alias is gone.
    pub fn ordinal_of(&self, index: usize) -> Option<usize> {
        let name = &self.children.get(index)?.name;
        Some(
            self.children[..index]
                .iter()
                .filter(|c| &c.name == name)
                .count(),
        )
    }

    /// Child indices are the addressing scheme the wire protocol uses.
    /// Mutable sibling of [`Node::child`], for applying pushed property
    /// updates to a cached tree.
    pub fn child_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        let mut n = self;
        for &i in path {
            n = n.children.get_mut(i)?;
        }
        Some(n)
    }

    /// Set a property in place, replacing it if present. Returns false if the
    /// path does not resolve, which means the cached tree has drifted from the
    /// device and the caller should re-sync rather than trust it.
    pub fn set_prop(&mut self, path: &[usize], prop: &str, value: Value) -> bool {
        let Some(n) = self.child_mut(path) else {
            return false;
        };
        match n.props.iter_mut().find(|(k, _)| k == prop) {
            Some(slot) => slot.1 = value,
            None => n.props.push((prop.to_string(), value)),
        }
        true
    }

    /// Insert `node` as child `index` of the node at `path`.
    ///
    /// The mutating half of [`crate::MSG_ADD_CHILD`]. An `index` at or past the
    /// end appends, which is the only form the RØDECaster App has been observed
    /// to send. Returns false if `path` does not resolve.
    pub fn add_child(&mut self, path: &[usize], index: usize, node: Node) -> bool {
        let Some(n) = self.child_mut(path) else {
            return false;
        };
        let at = index.min(n.children.len());
        n.children.insert(at, node);
        true
    }

    pub fn child(&self, path: &[usize]) -> Option<&Node> {
        let mut n = self;
        for &i in path {
            n = n.children.get(i)?;
        }
        Some(n)
    }

    pub fn get(&self, prop: &str) -> Option<&Value> {
        self.props.iter().find(|(k, _)| k == prop).map(|(_, v)| v)
    }

    pub fn to_json(&self, indent: usize) -> String {
        let pad = "  ".repeat(indent);
        let pad2 = "  ".repeat(indent + 1);
        let mut parts = vec![format!("{pad2}\"_\": {}", json_str(&self.name))];
        for (k, v) in &self.props {
            parts.push(format!("{pad2}{}: {}", json_str(k), v.to_json()));
        }
        if !self.children.is_empty() {
            let kids: Vec<String> = self
                .children
                .iter()
                .map(|c| c.to_json(indent + 2))
                .collect();
            parts.push(format!(
                "{pad2}\"_children\": [\n{}\n{pad2}]",
                kids.join(",\n")
            ));
        }
        format!("{pad}{{\n{}\n{pad}}}", parts.join(",\n"))
    }
}

// ------------------------------------------------------------ test fixtures

/// The root layout of a **power-cycled** Streamer X, transcribed rather than
/// invented: the run-length encoding of all 233 root child names of
/// a 233-child tree (also at
/// a pristine dump), firmware 1.2.1. The device was dumped before the
/// vendor app could touch it **in that session** — but not before it had ever
/// touched it. MEASURED 2026-08-21 by comparing against a factory-reset device:
/// this tree carries the app's sixteen-child insertion at raw 46..=61 and some
/// experiment residue besides (`MIX` row 1 unlinked, `STREAMERXSTREAMMIX` rows 5
/// and 6 at 0.0, `inactiveButtonsBrightness` 39 against the factory 64). It is
/// still the right reference for row NUMBERS, which are identical on a factory
/// device, and it is not a picture of an untouched unit.
///
/// Read the tables straight off it and they come out non-contiguous and
/// complete: `MIX` 120 rows at raw 49 and 74..=192, `STREAMERXSTREAMMIX` 12 at
/// raw 48 and 193..=203, `EFFECTS_PARAMETERS` 11 at raw 38..=45 and 62..=64,
/// `MIXMINUSES` 10 at raw 53 and 65..=73, `INPUTSOURCE` 12 at raw 204..=215,
/// `CHANNEL` 10 at raw 28..=37.
///
/// This is what pins the addressing tests to measured hardware rather than to
/// our reading of it: get the transcription wrong and the arithmetic below
/// stops landing on the raw indices measured on the device.
#[cfg(test)]
pub(crate) const LAYOUT_233: &[(&str, usize)] = &[
    ("PHYSICALINTERFACE", 1),
    ("DUCKER", 1),
    ("RECBUTTON", 1),
    ("RECORDER", 1),
    ("PLAYER", 1),
    ("EMERGENCYMUTE", 1),
    ("ENCODER", 1),
    ("GUI", 1),
    ("APP", 1),
    ("HEADPHONE", 4),
    ("OUTPUT", 1),
    ("MASTERCHANNEL", 1),
    ("SYSTEM", 1),
    ("NETWORK", 1),
    ("AUDIO", 1),
    ("STREAMERXMIXPRESET", 10),
    ("CHANNEL", 10),
    ("EFFECTS_PARAMETERS", 8),
    // raw 46..=61. Sixteen singletons of sixteen types that all recur further
    // down the tree; they were once mistaken for children the vendor app
    // inserts, and subtracted from every table (`docs/addressing.md`).
    // Two of them, the `STREAMERXSTREAMMIX` at raw 48 and the `MIX` at raw 49,
    // are row 0 of their tables (MEASURED: full six-property `MIX` row, 0.71
    // stream send), which is why subtracting them mis-addressed everything after.
    ("SIPPHONEBOOKARRAY", 1),
    ("SIPCALLING", 1),
    ("STREAMERXSTREAMMIX", 1),
    ("MIX", 1),
    ("FXPRESETS", 1),
    ("BUILD", 1),
    ("SIPADVANCED", 1),
    ("MIXMINUSES", 1),
    ("SHOWCONTROL", 1),
    ("SIPCALLSLOTS", 1),
    ("RADIORX", 1),
    ("RADIO", 1),
    ("PADRECORDER", 1),
    ("CURRENTSHOW", 1),
    ("SHOWS", 1),
    ("SOUNDPADS", 1),
    // raw 62..: the rest of each table, in the same document order.
    ("EFFECTS_PARAMETERS", 3),
    ("MIXMINUSES", 9),
    ("MIX", 119),
    ("STREAMERXSTREAMMIX", 11),
    ("INPUTSOURCE", 12),
    ("SHOWS", 1),
    ("CURRENTSHOW", 1),
    ("SHOWCONTROL", 1),
    ("RECORDINGS", 1),
    ("TEST", 1),
    ("BUILD", 1),
    ("THEME", 1),
    ("RADIO", 1),
    ("RADIORX", 1),
    ("PADRECORDER", 1),
    ("PADEFFECTS", 1),
    ("FXPRESETS", 1),
    ("SIPCALLSLOTS", 2),
    ("SIPCALLING", 1),
    ("SIPADVANCED", 1),
    ("SIPPHONEBOOKARRAY", 1),
];

/// The same device in the mutated state, transcribed from
/// a 240-child tree (dumped as
/// dumped with the vendor app connected): 240 root children.
///
/// Seven more than [`LAYOUT_233`], and the extras are not one block — `MIX`,
/// `STREAMERXSTREAMMIX`, `MIXMINUSES`, `EFFECTS_PARAMETERS`, `INPUTSOURCE`,
/// `SIPCALLSLOTS` and `SOUNDPADS` each hold one row more here. Which child of
/// each is the extra one is UNRESOLVED, which is exactly why this layout is
/// kept: it is the tree [`Node::table_anomaly`] has to reject.
#[cfg(test)]
pub(crate) const LAYOUT_240: &[(&str, usize)] = &[
    ("PHYSICALINTERFACE", 1),
    ("DUCKER", 1),
    ("RECBUTTON", 1),
    ("RECORDER", 1),
    ("PLAYER", 1),
    ("EMERGENCYMUTE", 1),
    ("ENCODER", 1),
    ("GUI", 1),
    ("APP", 1),
    ("HEADPHONE", 4),
    ("OUTPUT", 1),
    ("MASTERCHANNEL", 1),
    ("SYSTEM", 1),
    ("NETWORK", 1),
    ("AUDIO", 1),
    ("STREAMERXMIXPRESET", 10),
    ("CHANNEL", 10),
    ("EFFECTS_PARAMETERS", 8),
    ("SIPPHONEBOOKARRAY", 1),
    ("SIPCALLING", 1),
    ("STREAMERXSTREAMMIX", 1),
    ("MIX", 1),
    ("INPUTSOURCE", 1),
    ("FXPRESETS", 1),
    ("BUILD", 1),
    ("SIPADVANCED", 1),
    ("MIXMINUSES", 1),
    ("SHOWCONTROL", 1),
    ("EFFECTS_PARAMETERS", 1),
    ("SIPCALLSLOTS", 1),
    ("RADIORX", 1),
    ("RADIO", 1),
    ("PADRECORDER", 1),
    ("CURRENTSHOW", 1),
    ("SHOWS", 1),
    ("SOUNDPADS", 1),
    ("EFFECTS_PARAMETERS", 3),
    ("MIXMINUSES", 10),
    ("MIX", 120),
    ("STREAMERXSTREAMMIX", 12),
    ("INPUTSOURCE", 12),
    ("SHOWS", 1),
    ("CURRENTSHOW", 1),
    ("SHOWCONTROL", 1),
    ("RECORDINGS", 1),
    ("TEST", 1),
    ("BUILD", 1),
    ("THEME", 1),
    ("RADIO", 1),
    ("RADIORX", 1),
    ("SOUNDPADS", 1),
    ("PADRECORDER", 1),
    ("PADEFFECTS", 1),
    ("FXPRESETS", 1),
    ("SIPCALLSLOTS", 3),
    ("SIPCALLING", 1),
    ("SIPADVANCED", 1),
    ("SIPPHONEBOOKARRAY", 1),
];

/// Expand a run-length-encoded list of child type names into a root node.
#[cfg(test)]
pub(crate) fn layout_root(layout: &[(&str, usize)]) -> Node {
    Node {
        name: "Rodecaster".into(),
        props: Vec::new(),
        children: layout
            .iter()
            .flat_map(|&(name, n)| {
                std::iter::repeat_with(move || Node {
                    name: name.into(),
                    props: Vec::new(),
                    children: Vec::new(),
                })
                .take(n)
            })
            .collect(),
    }
}

/// `channelInputSource` of the ten `CHANNEL` rows, read straight out of the
/// pristine dump. Seven distinct inputs; two unused chains; row 9 repeats row
/// 6's id 9, which is UNRESOLVED.
#[cfg(test)]
pub(crate) const CHANNEL_INPUTS_233: [i32; 10] = [0, 1, 2, 11, 7, 8, 9, -1, -1, 9];

/// `streammixmixLevel` of the twelve `STREAMERXSTREAMMIX` rows, transcribed
/// from the pristine dump. Row 4 — the host PC — is one of the 0.71s; rows 5
/// and 6 were sitting at zero when the dump was taken.
#[cfg(test)]
pub(crate) const STREAM_LEVELS_233: [f64; 12] = [
    0.71, 0.71, 0.71, 0.71, 0.71, 0.0, 0.0, 0.71, 0.7, 0.7, 0.7, 0.7,
];

/// The `MIX` rows that were not at the table's resting `"0.7|-1"` in the
/// pristine dump. Ten of 120, transcribed.
///
/// Seven of them are `input_id * 10` for exactly the seven live inputs (0, 1,
/// 2, 7, 8, 9, 11 -> rows 0, 10, 20, 70, 80, 90, 110) and no other multiple of
/// ten is raised. That is corroboration for [`crate::MIX_ROW_STRIDE`], not a
/// second measurement of it; what rows 81, 91 and 111 are remains UNRESOLVED.
#[cfg(test)]
pub(crate) const MIX_LEVELS_233: [(usize, &str); 10] = [
    (0, "0.71|-1"),
    (10, "0.71|-1"),
    (20, "0.71|-1"),
    (70, "0.71|-1"),
    (80, "0.71|-1"),
    (81, "0.5|-1"),
    (90, "0.71|-1"),
    (91, "0.71|-1"),
    (110, "0.71|-1"),
    (111, "0.71|-1"),
];

/// The pristine layout with the properties the mixer code reads, all
/// transcribed from the same dump: `channelInputSource` per `CHANNEL`, the six
/// `MIX` properties every one of the 120 rows carries, and a level on every
/// `STREAMERXSTREAMMIX` row.
#[cfg(test)]
pub(crate) fn fixture_root() -> Node {
    let mut root = layout_root(LAYOUT_233);
    // Located by counting node types, not by hard-coded index — the same rule
    // the rest of the crate follows.
    let mut ids = CHANNEL_INPUTS_233.into_iter();
    for c in root.children.iter_mut().filter(|c| c.name == "CHANNEL") {
        if let Some(id) = ids.next() {
            c.props.push(("channelInputSource".into(), Value::Int(id)));
        }
    }
    let mut mix_row = 0usize;
    let mut stream_row = 0usize;
    for c in &mut root.children {
        match c.name.as_str() {
            "MIX" => {
                let level = MIX_LEVELS_233
                    .iter()
                    .find(|(r, _)| *r == mix_row)
                    .map(|(_, v)| *v)
                    .unwrap_or("0.7|-1");
                // Every MIX node in the pristine dump carries these six, the
                // lone one at raw 49 included: it is a row, not a stub.
                c.props
                    .push(("mixLevelWithAnchor".into(), Value::Str(level.into())));
                c.props.push(("mixLink".into(), Value::Bool(mix_row != 1)));
                c.props.push(("mixLinkRequest".into(), Value::Bool(false)));
                c.props
                    .push(("mixUnlinkRequest".into(), Value::Bool(false)));
                c.props.push(("mixMute".into(), Value::Bool(false)));
                c.props.push(("mixDisabled".into(), Value::Bool(false)));
                mix_row += 1;
            }
            "STREAMERXSTREAMMIX" => {
                let level = STREAM_LEVELS_233.get(stream_row).copied().unwrap_or(0.7);
                c.props
                    .push(("streammixmixLevel".into(), Value::Double(level)));
                stream_row += 1;
            }
            _ => {}
        }
    }
    root
}

/// The layout of a **factory-reset** device: 221 root children, and the first
/// tree this project ever saw that the vendor app had not touched.
///
/// MEASURED 2026-08-21, straight after `updateResetDeviceRequested`. Thirty-eight
/// runs for thirty-eight types — **every type is one unbroken run.** Compare
/// [`LAYOUT_233`], which needs forty-nine runs for the same thirty-nine types
/// because the app wedges sixteen children in at raw 46..=61.
#[cfg(test)]
pub(crate) const LAYOUT_221: &[(&str, usize)] = &[
    ("PHYSICALINTERFACE", 1),
    ("DUCKER", 1),
    ("RECBUTTON", 1),
    ("RECORDER", 1),
    ("PLAYER", 1),
    ("EMERGENCYMUTE", 1),
    ("ENCODER", 1),
    ("GUI", 1),
    ("APP", 1),
    ("HEADPHONE", 4),
    ("OUTPUT", 1),
    ("MASTERCHANNEL", 1),
    ("SYSTEM", 1),
    ("NETWORK", 1),
    ("AUDIO", 1),
    ("STREAMERXMIXPRESET", 10),
    ("CHANNEL", 10),
    ("EFFECTS_PARAMETERS", 11),
    ("MIXMINUSES", 10),
    ("MIX", 120),
    ("STREAMERXSTREAMMIX", 12),
    ("INPUTSOURCE", 12),
    ("SHOWS", 1),
    ("CURRENTSHOW", 1),
    ("SHOWCONTROL", 1),
    ("RECORDINGS", 1),
    ("TEST", 1),
    ("BUILD", 1),
    ("THEME", 1),
    ("SIPCALLSLOTS", 3),
    ("RADIO", 1),
    ("RADIORX", 1),
    ("SIPCALLING", 1),
    ("SIPADVANCED", 1),
    ("SOUNDPADS", 1),
    ("PADRECORDER", 1),
    ("PADEFFECTS", 1),
    ("FXPRESETS", 1),
];

#[cfg(test)]
pub(crate) fn fixture_root_221() -> Node {
    layout_root(LAYOUT_221)
}

/// The mutated tree, shape only — no test needs its property values, only that
/// its row counts are wrong.
#[cfg(test)]
pub(crate) fn fixture_root_240() -> Node {
    layout_root(LAYOUT_240)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The encoder must produce exactly what the decoder consumes — byte for
    /// byte, landing precisely on the end of the buffer. If these two ever
    /// drift, an add-child message describes a subtree the device will read as
    /// fiction, which is the same class of bug as the misaligned parse that
    /// produced the phantom 18-node block.
    #[test]
    fn put_tree_is_the_decoder_run_backwards() {
        let t = fixture_root();
        let mut b = Vec::new();
        put_tree(&mut b, &t);
        let mut r = Reader::new(&b);
        let back = r.tree().expect("re-decode");
        assert_eq!(r.pos, b.len(), "decoder must land exactly on the end");
        assert_eq!(back.to_json(0), t.to_json(0));
        assert_eq!(back.children.len(), 233);
    }

    /// Every value type the device actually uses, including the awkward ones:
    /// negative compressed ints and the empty string.
    #[test]
    fn roundtrip_value_types() {
        let n = Node {
            name: "T".into(),
            props: vec![
                ("i".into(), Value::Int(-12)),
                ("z".into(), Value::Int(0)),
                ("big".into(), Value::Int(196)),
                ("d".into(), Value::Double(0.71)),
                ("bt".into(), Value::Bool(true)),
                ("bf".into(), Value::Bool(false)),
                ("s".into(), Value::Str("0.71|-1".into())),
                ("empty".into(), Value::Str(String::new())),
            ],
            children: vec![Node {
                name: "K".into(),
                props: vec![],
                children: vec![],
            }],
        };
        let mut b = Vec::new();
        put_tree(&mut b, &n);
        let mut r = Reader::new(&b);
        let back = r.tree().expect("re-decode");
        assert_eq!(r.pos, b.len());
        assert_eq!(back.to_json(0), n.to_json(0));
    }

    /// A table is every child of its type in document order, split runs and
    /// all. The two nodes the old insertion rule threw away — raw 48 and raw
    /// 49 — are row 0 of their tables.
    #[test]
    fn a_table_is_every_child_of_its_type() {
        let root = fixture_root();
        assert_eq!(
            root.children.len(),
            233,
            "the pristine dump has 233 children"
        );

        let mix = root.table("MIX");
        assert_eq!(mix.len(), 120);
        let want: Vec<usize> = std::iter::once(49).chain(74..=192).collect();
        assert_eq!(mix, want, "120 rows at raw 49 and 74..=192");
        assert_eq!(mix[0], 49, "raw 49 is row 0, not a stray to skip");

        let sxm = root.table("STREAMERXSTREAMMIX");
        assert_eq!(sxm.len(), 12);
        let want: Vec<usize> = std::iter::once(48).chain(193..=203).collect();
        assert_eq!(sxm, want, "12 rows at raw 48 and 193..=203");

        assert_eq!(root.table("MIXMINUSES").len(), 10);
        assert_eq!(
            root.table("MIXMINUSES"),
            std::iter::once(53).chain(65..=73).collect::<Vec<_>>()
        );
        assert_eq!(root.table("INPUTSOURCE"), (204..=215).collect::<Vec<_>>());
        assert_eq!(root.table("CHANNEL"), (28..=37).collect::<Vec<_>>());
        assert!(root.table("NOSUCHTYPE").is_empty());

        // No child of a table's type is outside its table, so every row count
        // is the plain population count of that type.
        for (ty, rows) in Node::EXPECTED_ROWS {
            let total = root.children.iter().filter(|c| &c.name == ty).count();
            assert_eq!(root.table(ty).len(), total, "{ty}");
            assert_eq!(total, *rows, "{ty}");
        }
    }

    /// The measured address, and the frame that reproduces it.
    ///
    /// MEASURED on the pristine device: a 440 Hz tone playing to the Streamer
    /// X's USB sink, all twelve stream sends at 0.71, each row zeroed in turn.
    /// Row 4 — raw 196 — dropped the capture by 29.89 dB; the other eleven
    /// moved it by −0.02 dB. Row 4 is `CHANNEL{4}`, `channelInputSource` 7,
    /// the host PC. That one experiment establishes the row rule.
    #[test]
    fn table_resolves_the_measured_addresses() {
        let root = fixture_root();
        assert_eq!(
            root.resolve(&[Seg::Table("STREAMERXSTREAMMIX".into(), 4)])
                .unwrap(),
            vec![196]
        );
        assert_eq!(
            root.resolve(&[Seg::Table("CHANNEL".into(), 4)]).unwrap(),
            vec![32]
        );
        // Derived from the same rule, not separately measured.
        assert_eq!(
            root.resolve(&[Seg::Table("MIX".into(), 70)]).unwrap(),
            vec![143]
        );
        assert_eq!(
            root.resolve(&[Seg::Table("MIX".into(), 80)]).unwrap(),
            vec![153]
        );
        assert_eq!(
            root.resolve(&[Seg::Table("MIX".into(), 0)]).unwrap(),
            vec![49]
        );
        assert_eq!(
            root.resolve(&[Seg::Table("STREAMERXSTREAMMIX".into(), 0)])
                .unwrap(),
            vec![48]
        );

        // `[n]` and `{n}` are the same rule now: counting every node of the
        // type IS counting rows. They disagreed only while `table` subtracted
        // an insertion block, and that subtraction is what put the host PC's
        // send one node too high.
        for n in [0usize, 4, 11] {
            assert_eq!(
                root.resolve(&[Seg::Nth("STREAMERXSTREAMMIX".into(), n)])
                    .unwrap(),
                root.resolve(&[Seg::Table("STREAMERXSTREAMMIX".into(), n)])
                    .unwrap(),
            );
        }
        assert_eq!(
            root.resolve(&[Seg::Nth("MIX".into(), 70)]).unwrap(),
            vec![143]
        );

        // Past the last row is an error, not a silent walk into the next table.
        assert!(root.resolve(&[Seg::Table("MIX".into(), 120)]).is_err());
        assert!(root
            .resolve(&[Seg::Table("STREAMERXSTREAMMIX".into(), 12)])
            .is_err());
        assert!(root.resolve(&[Seg::Table("NOSUCHTYPE".into(), 0)]).is_err());
    }

    /// `EFFECTS_PARAMETERS` is the table that most obviously is not a run: raw
    /// 38..=45 then 62..=64, with 16 unrelated children in between. All 11 rows
    /// are addressable, and the last three — which "the longest contiguous run
    /// of the type" could not name at all — are rows 8, 9 and 10.
    ///
    /// (Whether all 11 really are one table is UNRESOLVED: the first 8 carry 20
    /// properties each and the last 3 carry 12. They are all the children of
    /// the type, which is the rule.)
    #[test]
    fn a_split_table_keeps_all_of_its_rows() {
        let root = fixture_root();
        let fx = root.table("EFFECTS_PARAMETERS");
        let want: Vec<usize> = (38..=45).chain(62..=64).collect();
        assert_eq!(fx, want, "11 rows in two runs, not the 8-row longest run");
        assert_eq!(fx.len(), 11);
        assert_eq!(
            root.resolve(&[Seg::Table("EFFECTS_PARAMETERS".into(), 8)])
                .unwrap(),
            vec![62]
        );
        assert_eq!(
            root.resolve(&[Seg::Table("EFFECTS_PARAMETERS".into(), 10)])
                .unwrap(),
            vec![64]
        );
        assert!(root
            .resolve(&[Seg::Table("EFFECTS_PARAMETERS".into(), 11)])
            .is_err());
        // Nothing of the type hides in the gap: the split is 8 + 3, not 8 + 1 + 3.
        assert!(!(46..=61).any(|i| root.children[i].name == "EFFECTS_PARAMETERS"));
    }

    /// Every child of a table's type has a row number, including the ones on
    /// the far side of a gap. There is no "not a row" case any more.
    #[test]
    fn every_child_of_a_table_type_has_a_row() {
        let root = fixture_root();
        assert_eq!(root.ordinal_of(49), Some(0), "raw 49 is MIX row 0");
        assert_eq!(root.ordinal_of(48), Some(0), "raw 48 is stream row 0");
        assert_eq!(root.ordinal_of(74), Some(1));
        assert_eq!(root.ordinal_of(143), Some(70));
        assert_eq!(root.ordinal_of(196), Some(4));
        assert_eq!(root.ordinal_of(233), None, "not a child at all");
    }

    /// The disproof, as a test. A run of 16 distinct, elsewhere-duplicated
    /// children at raw 45..=60 was read as "the children the RØDECaster App
    /// inserts when it connects" and subtracted from every table. Two of its
    /// members are row 0 of their tables, so subtracting it shifted every row
    /// after them by one — which is what put the host's stream send at raw 197
    /// when zeroing raw 196 is what measurably silences it.
    ///
    /// The detector that found that run was deleted 2026-08-22 along with the
    /// model; what has to keep passing is that the rows inside the range are
    /// ordinary rows. `docs/addressing.md` narrates the history.
    #[test]
    fn the_children_the_insertion_model_dropped_are_real_rows() {
        let root = fixture_root();
        assert!(root.table("MIX").contains(&49));
        assert!(root.table("STREAMERXSTREAMMIX").contains(&48));
        assert!(root.table("MIXMINUSES").contains(&53));

        // Raw 49 is a full six-property MIX row, identical in shape to raw 74:
        // it is not a stub, and shape cannot tell it from a row either.
        let keys = |i: usize| -> Vec<&str> {
            root.children[i]
                .props
                .iter()
                .map(|(k, _)| k.as_str())
                .collect()
        };
        assert_eq!(keys(49).len(), 6);
        assert_eq!(keys(49), keys(74));
    }

    /// A factory-reset device has **no split tables at all**, which disproves
    /// what this crate and every note used to say — that the splits are "the
    /// device's own layout, not evidence of anything inserted".
    ///
    /// MEASURED by factory-resetting the device and reading the tree back. The
    /// splits belong to the vendor app: it inserts sixteen children at raw
    /// 46..=61, eleven of them duplicated singletons and five of them `TYPE{0}`
    /// of a real table — which is why the block cannot simply be skipped.
    #[test]
    fn a_factory_tree_has_no_split_tables() {
        let factory = fixture_root_221();
        assert_eq!(factory.children.len(), 221);

        let types: std::collections::BTreeSet<&str> =
            factory.children.iter().map(|c| c.name.as_str()).collect();
        for ty in &types {
            let rows = factory.table(ty);
            let contiguous = rows.windows(2).all(|w| w[1] == w[0] + 1);
            assert!(contiguous, "{ty} is split on a factory device: {rows:?}");
        }

        // The app-touched tree of the same widths is NOT contiguous. Five
        // tables have their row 0 inside the inserted block; four of them end
        // up split by it. SOUNDPADS is the fifth and has only one row, so it is
        // displaced without being split — position, not splitness, is what the
        // block actually does.
        let touched = fixture_root();
        assert_eq!(touched.table("SOUNDPADS").len(), 1);
        for ty in ["MIX", "STREAMERXSTREAMMIX", "MIXMINUSES", "SIPCALLSLOTS"] {
            let rows = touched.table(ty);
            assert!(
                rows.windows(2).any(|w| w[1] != w[0] + 1),
                "{ty} should be split in the app-touched tree"
            );
        }

        // And the point of it all: the row NUMBERS are the same either way, so
        // every address in this crate resolves identically in both trees.
        for (ty, want) in Node::EXPECTED_ROWS {
            assert_eq!(
                factory.table(ty).len(),
                *want,
                "{ty} width on a factory tree"
            );
            assert_eq!(factory.table_anomaly(ty), None, "{ty} on a factory tree");
        }
    }

    /// The one check to run before writing: do the row counts match a
    /// power-cycled device? Silent on both addressable trees, loud on the
    /// 240-child one.
    ///
    /// This had **stopped running**. `a_factory_tree_has_no_split_tables` was
    /// once inserted between this test's doc comment and its own `fn`, which
    /// left the `#[test]` attached to that test instead — a duplicate there, and
    /// nothing here. Restored 2026-08-22; `cargo clippy --all-targets` names both
    /// halves ("duplicated attribute", "function is never used") and neither
    /// shows up in a plain `cargo test` run, which is why it survived so long.
    #[test]
    fn table_anomaly_flags_only_the_mutated_tree() {
        let root = fixture_root();
        for (ty, _) in Node::EXPECTED_ROWS {
            assert_eq!(root.table_anomaly(ty), None, "{ty} on the pristine tree");
        }
        assert_eq!(
            root.table_anomaly("NOSUCHTYPE"),
            None,
            "unknown types are not anomalies"
        );

        let mutated = fixture_root_240();
        assert_eq!(mutated.children.len(), 240);
        assert_eq!(mutated.table_anomaly("MIX"), Some((121, 120)));
        assert_eq!(mutated.table_anomaly("STREAMERXSTREAMMIX"), Some((13, 12)));
        assert_eq!(mutated.table_anomaly("EFFECTS_PARAMETERS"), Some((12, 11)));
        assert_eq!(mutated.table_anomaly("MIXMINUSES"), Some((11, 10)));
        assert_eq!(mutated.table_anomaly("INPUTSOURCE"), Some((13, 12)));
        // Added 2026-08-21: these two were omitted from EXPECTED_ROWS, so the
        // check passed a tree in which SOUNDPADS{0} is an EMPTY node and the
        // real pads are row 1. Seven types gain a row here, not five.
        assert_eq!(mutated.table_anomaly("SOUNDPADS"), Some((2, 1)));
        assert_eq!(mutated.table_anomaly("SIPCALLSLOTS"), Some((4, 3)));
        // The arithmetic that would have caught the omission on its own: the
        // extra children are one per widened table, and they account for the
        // whole difference in root child count.
        let widened: usize = Node::EXPECTED_ROWS
            .iter()
            .filter_map(|(ty, want)| mutated.table_anomaly(ty).map(|(found, _)| found - want))
            .sum();
        assert_eq!(widened, 7, "seven tables gain one row each");
        assert_eq!(
            mutated.children.len() - root.children.len(),
            widened,
            "and those seven are the entire difference in child count"
        );

        // Not everything grew: CHANNEL is the same ten rows in both trees.
        assert_eq!(mutated.table_anomaly("CHANNEL"), None);

        // The harm is in the real dump, not modelled here: this fixture carries
        // node counts, not contents. In a 240-child tree
        // the first SOUNDPADS row has zero children and the eight real pads are
        // row 1, so `SOUNDPADS{0}/PAD{5}` resolves into an empty node.
        assert_eq!(mutated.table("SOUNDPADS").len(), 2);

        // And this is the harm: the host PC's send is document position 4 on
        // the pristine device and 5 in the mutated tree, so a row number
        // carried across is off by one. Which child is extra is UNRESOLVED.
        assert_eq!(root.table("STREAMERXSTREAMMIX")[4], 196);
        assert_eq!(mutated.table("STREAMERXSTREAMMIX")[4], 200);
        assert_eq!(mutated.table("STREAMERXSTREAMMIX")[5], 201);
    }

    #[test]
    fn seg_parse_forms() {
        assert_eq!(Seg::parse("MIX{70}").unwrap(), Seg::Table("MIX".into(), 70));
        assert_eq!(
            Seg::parse("STREAMERXSTREAMMIX{4}").unwrap(),
            Seg::Table("STREAMERXSTREAMMIX".into(), 4)
        );
        assert_eq!(Seg::parse("MIX[70]").unwrap(), Seg::Nth("MIX".into(), 70));
        assert_eq!(Seg::parse("183").unwrap(), Seg::Index(183));
        assert_eq!(Seg::parse("MIX{0}").unwrap().to_string(), "MIX{0}");
    }

    #[test]
    fn seg_parse_rejects_malformed() {
        for bad in [
            "MIX{70",    // unclosed
            "MIX70}",    // no opener
            "MIX{7]",    // mismatched pair
            "MIX[7}",    // mismatched pair
            "MIX{}",     // no ordinal
            "MIX{-1}",   // no negative ordinals
            "MIX{a}",    // not a number
            "{70}",      // no node type
            "[70]",      // no node type
            "MIX{7}{2}", // double subscript
            "MIX{7}x",   // trailing junk
            "MIX}7{",    // inverted
            "MIX",       // bare type, no ordinal
            "",          // empty
        ] {
            assert!(Seg::parse(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn compressed_int_roundtrip() {
        for v in [0i32, 1, 5, 37, 127, 222, 62058, -1, -37] {
            let mut b = Vec::new();
            put_compressed_int(&mut b, v);
            assert_eq!(Reader::new(&b).compressed_int().unwrap(), v, "v={v}");
        }
    }

    #[test]
    fn known_wire_samples() {
        // From a real capture: potMax = int 127
        let b = [0x01, 0x05, 0x01, 0x7f, 0x00, 0x00, 0x00];
        assert_eq!(Reader::new(&b).value().unwrap(), Value::Int(127));
        // meterLevelL = double 1.0
        let b = [0x01, 0x09, 0x04, 0, 0, 0, 0, 0, 0, 0xf0, 0x3f];
        assert_eq!(Reader::new(&b).value().unwrap(), Value::Double(1.0));
        // meterStereo = bool true / false
        assert_eq!(
            Reader::new(&[0x01, 0x01, 0x02]).value().unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            Reader::new(&[0x01, 0x01, 0x03]).value().unwrap(),
            Value::Bool(false)
        );
    }

    #[test]
    fn value_roundtrip() {
        for v in [
            Value::Int(127),
            Value::Bool(true),
            Value::Bool(false),
            Value::Double(0.71),
            Value::Str("0.71|-1".into()),
            Value::Int64(-5),
            Value::Void,
        ] {
            let mut b = Vec::new();
            put_value(&mut b, &v);
            assert_eq!(Reader::new(&b).value().unwrap(), v, "{v:?}");
        }
    }

    /// Every table address the crate hands out, checked against the transcribed
    /// layout of the real 233-child dump ([`LAYOUT_233`]) rather than against a
    /// hand-built replica: the row counts, the raw runs each table is split
    /// across, and the measured address.
    #[test]
    fn addresses_resolve_against_the_real_device_layout() {
        let root = fixture_root();
        assert_eq!(root.children.len(), 233);

        // Runs, written out. Three of these tables are split HERE because this
        // fixture models an app-touched tree; a factory device has no split
        // tables at all. Either way every row is present and counted.
        let runs = |ty: &str| -> Vec<(usize, usize)> {
            let rows = root.table(ty);
            let mut out: Vec<(usize, usize)> = Vec::new();
            for i in rows {
                match out.last_mut() {
                    Some(last) if last.1 + 1 == i => last.1 = i,
                    _ => out.push((i, i)),
                }
            }
            out
        };
        assert_eq!(runs("MIX"), vec![(49, 49), (74, 192)]);
        assert_eq!(runs("STREAMERXSTREAMMIX"), vec![(48, 48), (193, 203)]);
        assert_eq!(runs("EFFECTS_PARAMETERS"), vec![(38, 45), (62, 64)]);
        assert_eq!(runs("MIXMINUSES"), vec![(53, 53), (65, 73)]);
        assert_eq!(runs("INPUTSOURCE"), vec![(204, 215)]);
        assert_eq!(runs("CHANNEL"), vec![(28, 37)]);

        // MEASURED: zeroing raw 196 drops the host PC's audio by 29.89 dB.
        assert_eq!(
            root.resolve(&[Seg::Table("STREAMERXSTREAMMIX".into(), 4)])
                .unwrap(),
            vec![196]
        );
        // The same row, reached the way the mixer code reaches it.
        assert_eq!(root.table("STREAMERXSTREAMMIX")[4], 196);
        assert_eq!(root.table("CHANNEL")[4], 32);
        assert_eq!(
            root.children[32].get("channelInputSource"),
            Some(&Value::Int(7)),
            "channel 4 is input 7, the host PC"
        );
        assert_eq!(root.table("MIX")[70], 143);
        assert_eq!(root.table("MIX")[80], 153);

        // Every row of every table round-trips index -> row -> index.
        for (ty, _) in Node::EXPECTED_ROWS {
            for (row, &raw) in root.table(ty).iter().enumerate() {
                assert_eq!(root.children[raw].name, *ty);
                assert_eq!(root.ordinal_of(raw), Some(row), "{ty}{{{row}}}");
                assert_eq!(
                    root.resolve(&[Seg::Table(ty.to_string(), row)]).unwrap(),
                    vec![raw],
                    "{ty}{{{row}}}"
                );
            }
        }
    }

    /// The `MIX` levels that were raised in the pristine dump line up with the
    /// stride: rows `input_id * 10` for all seven live inputs and no other
    /// multiple of ten. Corroboration for [`crate::MIX_ROW_STRIDE`], not a
    /// second measurement of it — the columns are still UNRESOLVED.
    #[test]
    fn the_raised_mix_rows_are_the_live_inputs_times_ten() {
        let root = fixture_root();
        let raised: Vec<usize> = root
            .table("MIX")
            .iter()
            .enumerate()
            .filter(|(_, &raw)| {
                root.children[raw].get("mixLevelWithAnchor") == Some(&Value::Str("0.71|-1".into()))
            })
            .map(|(row, _)| row)
            .collect();
        assert_eq!(raised, vec![0, 10, 20, 70, 80, 90, 91, 110, 111]);

        let live: Vec<usize> = {
            let mut v: Vec<usize> = CHANNEL_INPUTS_233
                .iter()
                .filter(|&&i| i >= 0)
                .map(|&i| i as usize * 10)
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        assert_eq!(live, vec![0, 10, 20, 70, 80, 90, 110]);
        for row in &live {
            assert!(raised.contains(row), "row {row} should be raised");
        }
        // No multiple of ten outside the live inputs is raised.
        for row in raised.iter().filter(|r| *r % 10 == 0) {
            assert!(
                live.contains(row),
                "row {row} is raised but no input maps to it"
            );
        }
    }
}
