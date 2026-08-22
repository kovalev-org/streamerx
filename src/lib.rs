//! Control RØDE Streamer X (and relatives) over their vendor HID protocol.
//!
//! The device keeps its entire configuration in a JUCE [`ValueTree`], and the
//! RØDECaster App is just a remote editor for it. On connect the device dumps
//! the whole tree; after that both sides exchange single-property deltas.
//!
//! Child indices are the only thing the wire speaks, and they move between
//! sessions, so resolve a path against the tree you just read rather than
//! keeping the number:
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use streamerx::{Streamer, vt::Value};
//! let mut dev = Streamer::open_default()?;
//! let tree = dev.sync()?;
//! println!("{} children", tree.children.len());
//! // Silence the host PC's stream-mix send. MEASURED on a power-cycled
//! // device: of the twelve stream rows, zeroing channel 4 dropped a 440 Hz
//! // tone playing through the PC by 29.89 dB and the other eleven by 0.02 dB.
//! let path = streamerx::stream_path(&tree, 4)?;
//! dev.set(&path, streamerx::PROP_STREAM_LEVEL, Value::Double(0.0))?;
//! # Ok(()) }
//! ```
//!
//! # Subscribing to changes
//!
//! The device pushes every change it makes for itself — a gain knob turned, the
//! mute button pressed, the ten parameters it derives from a VoxLab dial. Hold
//! one [`Streamer`] open and pump it; each call returns the events it applied
//! and leaves [`Streamer::tree`] current, so a monitor never re-reads the whole
//! tree:
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::time::Duration;
//! use streamerx::{Event, Streamer};
//! let mut dev = Streamer::open_default()?;
//! dev.sync()?;
//! loop {
//!     for ev in dev.pump_collect(Duration::from_millis(200))? {
//!         if let Event::Property { path, prop, value } = ev {
//!             println!("{path:?} {prop} = {}", value.to_json());
//!         }
//!     }
//! }
//! # }
//! ```
//!
//! Keeping that handle open has a second effect on Linux, and it is not
//! optional: `usbhid` polls the device's interrupt-IN endpoint only while some
//! process holds the `hidraw` node, and a physical panel event that lands with
//! nothing polling wedges the front panel until a reboot. A program that holds a
//! session open is safe by construction. A program that opens, writes and exits
//! is not, unless the kernel is told to poll for itself with the
//! `usbhid.quirks=0x19f7:0x0038:0x400` (`HID_QUIRK_ALWAYS_POLL`) quirk — see
//! `docs/kernel-quirk.md`.
//!
//! [`ValueTree`]: https://docs.juce.com/master/classValueTree.html

pub mod hid;
pub mod vt;

use hid::Hid;
use std::io;
use std::time::Duration;
use vt::{Node, Reader, Seg, Value};

/// Body byte 0: a single property changed somewhere in the tree.
pub const MSG_PROPERTY: u8 = 0x01;
/// Body byte 0: the complete tree follows.
pub const MSG_FULL_STATE: u8 = 0x02;

/// Host -> device: insert a whole subtree as a child of an existing node.
///
/// CAPTURED 2026-08-21. On connecting to a factory-reset device the RØDECaster
/// App found `SIPPHONEBOOKARRAY` missing and created it, in one 24-byte
/// message that decodes with no bytes left over:
///
/// ```text
/// 03 00 01 dd 53 49 50 50 48 4f 4e 45 42 4f 4f 4b 41 52 52 41 59 00 00 00
/// ^  ^  ^^^^^ ^-- put_string("SIPPHONEBOOKARRAY") ------------------^  ^  ^
/// |  |  |                                                             |  |
/// |  |  index 221 (append: the tree had 221 children)      nProps 0 --+  |
/// |  parent path, 0 levels = the root                       nChildren 0 -+
/// message type
/// ```
///
/// So the body is `path.len(), path*, index, tree` — the property message's
/// addressing followed by [`vt::put_tree`] of the new node. The device grew to
/// 222 children with the new node at raw 221, MEASURED by dumping it after.
pub const MSG_ADD_CHILD: u8 = 0x03;

/// The four bytes the RØDECaster App sends to open a session. Their meaning is
/// not known; the device answers with [`MSG_FULL_STATE`]. Captured verbatim
/// from RØDECaster App 2.0.111.
pub const HELLO: [u8; 4] = [0xad, 0x10, 0xa7, 0xb0];

#[derive(Debug)]
pub enum Event {
    /// The device sent its complete state.
    FullState(Node),
    /// One property changed. `path` is a chain of child indices from the root.
    Property {
        path: Vec<usize>,
        prop: String,
        value: Value,
    },
    /// A subtree was inserted. `parent` is a chain of child indices from the
    /// root, `index` the position among that node's children.
    AddChild {
        parent: Vec<usize>,
        index: usize,
        node: Node,
    },
    /// A message whose type byte we do not model yet.
    Unknown { msg_type: u8, body: Vec<u8> },
}

pub struct Streamer {
    pub hid: Hid,
    /// Last known full state, updated by [`Streamer::sync`].
    pub tree: Option<Node>,
}

impl Streamer {
    pub fn open_default() -> io::Result<Streamer> {
        Ok(Streamer {
            hid: Hid::open_default()?,
            tree: None,
        })
    }

    pub fn open(path: &std::path::Path) -> io::Result<Streamer> {
        Ok(Streamer {
            hid: Hid::open(path)?,
            tree: None,
        })
    }

    /// Open a session and read the device's whole configuration tree.
    pub fn sync(&mut self) -> io::Result<Node> {
        self.hid.drain(Duration::from_millis(50));
        self.hid.send(&HELLO)?;

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            match self.poll(Duration::from_secs(2))? {
                Some(Event::FullState(n)) => {
                    self.tree = Some(n.clone());
                    return Ok(n);
                }
                Some(_) => continue,
                None => break,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "device did not send its state tree",
        ))
    }

    /// Read the next event, or `None` on timeout.
    pub fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        let Some(body) = self.hid.recv(timeout)? else {
            return Ok(None);
        };
        Ok(Some(decode_message(&body)))
    }

    /// Set one property. `path` addresses a node by child index from the root.
    pub fn set(&mut self, path: &[usize], prop: &str, value: Value) -> io::Result<()> {
        self.hid.send(&encode_property(path, prop, &value))
    }

    /// Is our file descriptor still the device's current node?
    ///
    /// hidraw numbers move on every replug, so after a power cycle the fd we
    /// hold may point at nothing - or worse, at some other device that took the
    /// number. Re-resolving by HID_ID is a cheap sysfs scan with no device I/O.
    pub fn is_current(&self) -> bool {
        if self.hid.is_stale() {
            return false;
        }
        match hid::find() {
            Ok(p) => p == self.hid.path,
            Err(_) => false,
        }
    }

    /// Re-resolve the device and start a fresh session, discarding the cache.
    ///
    /// The cache MUST be dropped: serving a pre-replug tree is worse than
    /// failing, because it looks exactly like a healthy answer.
    pub fn reopen(&mut self) -> io::Result<Node> {
        self.tree = None;
        self.hid = hid::Hid::open_default()?;
        self.sync()
    }

    /// Fold one event into the cached tree. Returns false if a property push
    /// did not resolve, which means the cache has drifted and the caller
    /// should re-sync instead of trusting it.
    pub fn apply_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::FullState(n) => {
                self.tree = Some(n.clone());
                true
            }
            Event::Property { path, prop, value } => match self.tree.as_mut() {
                Some(t) => t.set_prop(path, prop, value.clone()),
                None => false,
            },
            Event::AddChild {
                parent,
                index,
                node,
            } => match self.tree.as_mut() {
                Some(t) => t.add_child(parent, *index, node.clone()),
                None => false,
            },
            Event::Unknown { .. } => true,
        }
    }

    /// Drain whatever the device has pushed, folding it into the cache and
    /// returning the events it applied.
    ///
    /// **This is the subscription API.** Hold a [`Streamer`] open and call it in
    /// a loop: every device-originated change — a knob turn, a mute press, each
    /// parameter the firmware derives for itself — arrives as an [`Event`] with
    /// [`Streamer::tree`] already updated to match, so a monitor never asks for
    /// the whole tree again. See the crate docs for a worked loop.
    pub fn pump_collect(&mut self, budget: Duration) -> io::Result<Vec<Event>> {
        let deadline = std::time::Instant::now() + budget;
        let mut evs = Vec::new();
        while std::time::Instant::now() < deadline {
            match self.poll(Duration::from_millis(5))? {
                Some(ev) => {
                    self.apply_event(&ev);
                    evs.push(ev);
                }
                None => break,
            }
        }
        Ok(evs)
    }
}

pub fn encode_property(path: &[usize], prop: &str, value: &Value) -> Vec<u8> {
    let mut b = vec![MSG_PROPERTY];
    vt::put_compressed_int(&mut b, path.len() as i32);
    for &i in path {
        vt::put_compressed_int(&mut b, i as i32);
    }
    vt::put_string(&mut b, prop);
    vt::put_value(&mut b, value);
    b
}

pub fn decode_message(body: &[u8]) -> Event {
    if body.is_empty() {
        return Event::Unknown {
            msg_type: 0,
            body: Vec::new(),
        };
    }
    let mt = body[0];
    let mut r = Reader::new(&body[1..]);
    match mt {
        MSG_FULL_STATE => match r.tree() {
            // A ValueTree is self-delimiting, so a correct parse must land
            // exactly on the end of the body. Anything else means we lost or
            // duplicated a report and the tree we just built is fiction.
            Ok(n) if r.pos == body.len() - 1 => Event::FullState(n),
            Ok(_) | Err(_) => Event::Unknown {
                msg_type: mt,
                body: body.to_vec(),
            },
        },
        MSG_PROPERTY => {
            let parsed = (|| {
                let levels = r.compressed_int()?;
                let mut path = Vec::new();
                for _ in 0..levels.max(0) {
                    path.push(r.compressed_int()? as usize);
                }
                let prop = r.string()?;
                let value = r.value()?;
                Ok::<_, vt::Error>((path, prop, value))
            })();
            match parsed {
                Ok((path, prop, value)) => Event::Property { path, prop, value },
                Err(_) => Event::Unknown {
                    msg_type: mt,
                    body: body.to_vec(),
                },
            }
        }
        MSG_ADD_CHILD => {
            let parsed = (|| {
                let levels = r.compressed_int()?;
                let mut parent = Vec::new();
                for _ in 0..levels.max(0) {
                    parent.push(r.compressed_int()? as usize);
                }
                let index = r.compressed_int()? as usize;
                let node = r.tree()?;
                Ok::<_, vt::Error>((parent, index, node))
            })();
            match parsed {
                // Same self-delimiting check as the full state: a subtree that
                // does not end exactly on the end of the body means we lost a
                // report, and the node we just built is fiction.
                Ok((parent, index, node)) if r.pos == body.len() - 1 => Event::AddChild {
                    parent,
                    index,
                    node,
                },
                _ => Event::Unknown {
                    msg_type: mt,
                    body: body.to_vec(),
                },
            }
        }
        _ => Event::Unknown {
            msg_type: mt,
            body: body.to_vec(),
        },
    }
}

/// Encode [`MSG_ADD_CHILD`]. Included so the reference implementation can emit
/// every message type the wire protocol has; nothing in this crate sends one,
/// because everything the Streamer X exposes already exists in its tree.
pub fn encode_add_child(parent: &[usize], index: usize, node: &Node) -> Vec<u8> {
    let mut b = vec![MSG_ADD_CHILD];
    vt::put_compressed_int(&mut b, parent.len() as i32);
    for &i in parent {
        vt::put_compressed_int(&mut b, i as i32);
    }
    vt::put_compressed_int(&mut b, index as i32);
    vt::put_tree(&mut b, node);
    b
}

// --------------------------------------------------------------- mixer map
//
// The addressing rule for the mixer. It is expressed in table rows
// ([`vt::Node::table`]) — row n is the nth child of that type in document
// order — and never in raw indices, because the tree gains and loses children:
// root child counts of 222, 233 and 240 have all been seen on one device, and
// every raw index after a change moves.
//
//     monitor cell for input i   = MIX{i * MIX_ROW_STRIDE}
//     stream node for channel c  = STREAMERXSTREAMMIX{c}
//     input id of channel c      = CHANNEL{c}.channelInputSource
//
// Per claim, on a Streamer X running firmware 1.2.1:
//
// MEASURED   STREAMERXSTREAMMIX{4} is the host PC's stream-mix send, and the
//            row rule itself. On a power-cycled device, with a 440 Hz tone
//            playing to the Streamer X's USB sink and all twelve stream rows
//            at 0.71, zeroing each row in turn moved the captured level by
//            -29.89 dB for row 4 (raw 196) and -0.02 dB for the other eleven.
//            Row 4 is CHANNEL{4}, channelInputSource 7 — which also confirms
//            the vendor app's channel labels.
// MEASURED   channelInputSource per CHANNEL row, read straight out of the tree.
// MEASURED   but in the mutated 240-child tree, so quotable only as dated
//            evidence: raw 201 silenced the PC (twice, to exact digital zero),
//            raw 197 was the mic's send, raw 147 was input
//            7's monitor fader (listening bisection). Those raw indices are
//            document positions 5, 1 and 71 in that tree and 4, 0 and 70 on a
//            power-cycled one; see [`vt::Node::table_anomaly`].
// INFERRED   the row-stride arithmetic that turns an input id into a MIX row.
//            One cell of it was measured; see [`MIX_ROW_STRIDE`].
// UNRESOLVED which column of the MIX grid the measured cell is, and what any
//            other column addresses.

pub const TYPE_AUDIO: &str = "AUDIO";
pub const TYPE_MIX: &str = "MIX";
pub const TYPE_STREAM_MIX: &str = "STREAMERXSTREAMMIX";
pub const TYPE_CHANNEL: &str = "CHANNEL";

/// Left fader of a strip: a plain `double` 0..1.
///
/// MEASURED, pristine dump: the twelve rows read 0.71, 0.71, 0.71, 0.71, 0.71,
/// 0.0, 0.0, 0.71, 0.70, 0.70, 0.70, 0.70. The rows that back a live strip sit
/// at 0.71 and the tail of the table rests at 0.70, so 0.70 is *not* the value
/// to restore a live strip to after zeroing it — 0.71 is.
pub const PROP_STREAM_LEVEL: &str = "streammixmixLevel";
/// Right fader of a strip: the string `"position|anchor"`, not a number.
pub const PROP_MONITOR_LEVEL: &str = "mixLevelWithAnchor";
/// Which physical input a `CHANNEL` chain is wired to. `-1` means none.
pub const PROP_INPUT_SOURCE: &str = "channelInputSource";

/// A momentary press on one of the front panel's mute buttons.
pub const PROP_MUTE_PRESSED: &str = "mutePressed";
/// Status mirror of the mic mute. **Never write it** — see [`mic_mute_paths`].
pub const PROP_EMERGENCY_MUTE: &str = "emergencyMuteActive";

/// How many `SOLOMUTEBUTTON` rows one press of the front-panel mic mute moves.
///
/// MEASURED from a capture of a real press: three, and all three in one go.
pub const MIC_MUTE_BUTTONS: usize = 3;

/// The nodes a front-panel mic-mute press writes, in the order it writes them.
///
/// **This is the only correct way to mute the mic from a host.** Writing
/// [`PROP_EMERGENCY_MUTE`] directly sets the flag without moving the mute, and
/// on 2026-08-20 doing so left the device's mute logic INVERTED — red LED
/// passing audio, green LED silent — until a power cycle. It is a status
/// mirror, not a control, which is why this crate exposes no setter for it.
///
/// Resolve these against the tree you are about to write in. They land at raw
/// `0/93`, `0/94`, `0/95` on this firmware — 4 `POT` + 7 `FADER` + 18 `METER` +
/// 64 `PADBUTTON` put the `SOLOMUTEBUTTON` block at 93 — but that arithmetic is
/// dated evidence, not an address: widen the 64-slot pad block and the same
/// three numbers write to a pad instead.
pub fn mic_mute_paths(tree: &Node) -> Result<Vec<Vec<usize>>, vt::Error> {
    (0..MIC_MUTE_BUTTONS)
        .map(|n| {
            tree.resolve(&[
                Seg::Table("PHYSICALINTERFACE".into(), 0),
                Seg::Table("SOLOMUTEBUTTON".into(), n),
            ])
        })
        .collect()
}

/// Is the mic muted? Reads [`PROP_EMERGENCY_MUTE`], the flag the buttons drive.
pub fn emergency_mute(tree: &Node) -> Option<bool> {
    let row = *tree.table("EMERGENCYMUTE").first()?;
    match tree.child(&[row])?.get(PROP_EMERGENCY_MUTE) {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

/// Monitor cells of consecutive input ids sit this far apart in the `MIX`
/// table: input *i*'s fader is row `i * MIX_ROW_STRIDE`.
///
/// MEASURED: one cell. Raw 147 is inputId 7's monitor fader, found by listening
/// bisection in the 240-child session (a 240-child tree,
/// dumped with the vendor app connected). That is document position 71 in that
/// tree, and position 70 on a power-cycled
/// device — one less, like every other row past the extra child that tree
/// carries — which is 7 * 10.
///
/// CORROBORATED, not re-measured: in the pristine dump the `MIX` rows raised to
/// 0.71 are 0, 10, 20, 70, 80, 90, 110 — exactly `input_id * 10` for all seven
/// live inputs and no other multiple of ten — plus 81, 91 and 111. Ten of 120
/// rows differ from the resting 0.70 and seven of them land where the stride
/// says a live input's fader is. (An earlier note claimed this pattern did not
/// reproduce in any surviving dump; that was written against the mutated tree,
/// where only rows 90, 91, 110 and 111 stand out.)
///
/// INFERRED: that the 120 rows are a 12 x 10 grid flattened row-major, one row
/// per input and one column per destination bus.
///
/// UNRESOLVED: which column the measured cell is, and what the other nine
/// address. Rows 81, 91 and 111 are raised and no input maps to them. Nothing
/// about the geometry beyond the one measured cell is established.
pub const MIX_ROW_STRIDE: usize = 10;

/// MEASURED: every one of the 120 `MIX` rows in the pristine dump carries
/// anchor `-1`, and the vendor app writes `-1` too, so a level written as
/// `"0.5|-1"` is the same bytes the app sends. The position is fader travel,
/// not gain: the taper is steep — 0.05 is inaudible, 0.5 and 0.7 sound close
/// (INFERRED from listening, not from a measured curve).
pub const MONITOR_ANCHOR: &str = "-1";

/// Build the string a monitor cell wants, from the position as the user wrote
/// it. The text is passed through rather than reformatted so `0.50` stays
/// `0.50` and a level of zero does not become `0`.
pub fn monitor_level(position: &str) -> Value {
    Value::Str(format!("{position}|{MONITOR_ANCHOR}"))
}

/// Fader position out of a `"position|anchor"` string.
pub fn monitor_position(v: &Value) -> Option<f64> {
    match v {
        Value::Str(s) => s.split('|').next()?.trim().parse().ok(),
        Value::Double(d) => Some(*d),
        _ => None,
    }
}

/// Path to the monitor-fader cell of one input id.
pub fn monitor_path(tree: &Node, input_id: i32) -> Result<Vec<usize>, vt::Error> {
    if input_id < 0 {
        return Err(vt::Error(format!(
            "input id {input_id} is not an input (an unused CHANNEL chain)"
        )));
    }
    let cell = input_id as usize * MIX_ROW_STRIDE;
    tree.resolve(&[Seg::Table(TYPE_MIX.to_string(), cell)])
}

/// Path to the stream-mix send of one channel.
pub fn stream_path(tree: &Node, channel: usize) -> Result<Vec<usize>, vt::Error> {
    tree.resolve(&[Seg::Table(TYPE_STREAM_MIX.to_string(), channel)])
}

/// The input id a channel is wired to, `-1` when the chain is unused.
pub fn channel_input(tree: &Node, channel: usize) -> Option<i32> {
    let raw = *tree.table(TYPE_CHANNEL).get(channel)?;
    match tree.children.get(raw)?.get(PROP_INPUT_SOURCE)? {
        Value::Int(i) => Some(*i),
        Value::Int64(i) => Some(*i as i32),
        _ => None,
    }
}

/// The Streamer X's front-panel strips, by input id. Read off the vendor app
/// at 6x zoom; the UI order (left to right) is 0, 1, 2, 11, 8, 7, 9, which is
/// *not* channel order — strips 5 and 6 are swapped relative to the CHANNEL
/// table.
pub const STRIP_ORDER: [i32; 7] = [0, 1, 2, 11, 8, 7, 9];

/// Advanced-mode parameters in real units: Hz, dB, ms, ratios.
///
/// Every DSP parameter in the tree is a normalised `f64` in 0..1 and the vendor
/// app shows the real unit. This module is that mapping, in both directions, so
/// a host can say "high-pass at 80 Hz" instead of "hpfFrequency 0.577".
///
/// The curves were measured by sweeping each knob in the vendor app while
/// capturing usbmon and reading the app's own readout at each position
/// against the vendor app's own display, then checked against each parameter's default — a value
/// nobody chose for the test. `docs/dsp.md` carries the derivations and
/// the residuals; the tests here pin every published check.
///
/// **The mapping is channel-generic.** Derived on `CHANNEL{0}`, it predicts the
/// app's readouts on `CHANNEL{1}` too (MEASURED: `hpfFrequency` 0.527046 shows
/// as 70.0 Hz and `deesserFrequency` 0.773976 as exactly 5000 Hz on the headset
/// channel), so it applies to any of the three processed inputs.
pub mod dsp {
    /// What a converted number is measured in.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Unit {
        Hz,
        Db,
        Ms,
        /// Compression ratio, as the *n* in `n:1`.
        Ratio,
        Percent,
        DbPerOctave,
        /// −100 hard left, 0 centre, +100 hard right.
        Pan,
    }

    impl Unit {
        pub fn suffix(self) -> &'static str {
            match self {
                Unit::Hz => "Hz",
                Unit::Db => "dB",
                Unit::Ms => "ms",
                Unit::Ratio => ":1",
                Unit::Percent => "%",
                Unit::DbPerOctave => "dB/Oct",
                Unit::Pan => "",
            }
        }
    }

    /// The shape of one parameter's curve. Three families cover everything
    /// except the noise gate's range, which is the lone square root.
    #[derive(Debug, Clone, Copy)]
    enum Curve {
        /// `a + b*v`
        Linear(f64, f64),
        /// `a + b*v²` — every frequency except the de-esser's, and the ratios.
        Quadratic(f64, f64),
        /// `a * b^v` — every time constant, and the de-esser frequency.
        Exponential(f64, f64),
        /// `-100 + 100*√(1-v)`. INVERTED: v=0 is 0 dB of attenuation, v=1 is
        /// −100 dB. A JUCE `NormalisableRange(-100, 0, skew 2.0)` driven by
        /// `1 - v`; an identity, not a fit (max residual 7e-15 dB).
        GateRange,
    }

    impl Curve {
        fn to_real(self, v: f64) -> f64 {
            match self {
                Curve::Linear(a, b) => a + b * v,
                Curve::Quadratic(a, b) => a + b * v * v,
                Curve::Exponential(a, b) => a * b.powf(v),
                Curve::GateRange => -100.0 + 100.0 * (1.0 - v).sqrt(),
            }
        }

        /// The inverse. Returns NaN outside the curve's domain, which
        /// [`from_unit`] turns into `None`.
        fn to_norm(self, real: f64) -> f64 {
            match self {
                Curve::Linear(a, b) => (real - a) / b,
                // sqrt of a negative is NaN, which is the answer we want.
                Curve::Quadratic(a, b) => ((real - a) / b).sqrt(),
                // ln of a non-positive is NaN or -inf, likewise.
                Curve::Exponential(a, b) => (real / a).ln() / b.ln(),
                // Squaring throws the sign away, so −101 dB would come back as
                // a perfectly valid 0.9999 without this guard. The range is
                // −100..0 dB and nothing outside it is representable.
                Curve::GateRange if !(-100.0..=0.0).contains(&real) => f64::NAN,
                Curve::GateRange => 1.0 - ((real + 100.0) / 100.0).powi(2),
            }
        }
    }

    /// Every parameter whose real unit is known, with its curve.
    ///
    /// `eqLowQ`, `eqMidQ` and `eqHighQ` are deliberately absent: they are live
    /// and writable, but the vendor app has no UI for them, so there is no
    /// displayed number to have calibrated against (`docs/dsp.md`).
    const CURVES: &[(&str, Curve, Unit)] = &[
        ("hpfFrequency", Curve::Quadratic(20.0, 180.0), Unit::Hz),
        ("hpfSlope", Curve::Linear(6.0, 18.0), Unit::DbPerOctave),
        ("noiseGateThreshold", Curve::Linear(-60.0, 60.0), Unit::Db),
        (
            "noiseGateAttack",
            Curve::Exponential(0.1, 10000.0),
            Unit::Ms,
        ),
        ("noiseGateHold", Curve::Exponential(50.0, 40.0), Unit::Ms),
        ("noiseGateRelease", Curve::Exponential(50.0, 40.0), Unit::Ms),
        ("noiseGateRange", Curve::GateRange, Unit::Db),
        (
            "noiseGateHysteresis",
            Curve::Linear(0.0, 100.0),
            Unit::Percent,
        ),
        ("compressorThreshold", Curve::Linear(-60.0, 60.0), Unit::Db),
        ("compressorRatio", Curve::Quadratic(1.5, 3.0), Unit::Ratio),
        ("compressorAttack", Curve::Exponential(0.1, 100.0), Unit::Ms),
        ("compressorRelease", Curve::Exponential(5.0, 40.0), Unit::Ms),
        ("compressorGain", Curve::Linear(0.0, 9.0), Unit::Db),
        ("deesserThreshold", Curve::Linear(-60.0, 60.0), Unit::Db),
        ("deesserRatio", Curve::Quadratic(1.0, 9.0), Unit::Ratio),
        ("deesserAttack", Curve::Exponential(0.1, 100.0), Unit::Ms),
        // NOT the compressor's release: the de-esser shares the *gate's* curve
        // here while sharing the compressor's attack. The families are mixed
        // per parameter, so check each one.
        ("deesserRelease", Curve::Exponential(50.0, 40.0), Unit::Ms),
        ("deesserGain", Curve::Linear(0.0, 9.0), Unit::Db),
        (
            "deesserFrequency",
            Curve::Exponential(1000.0, 8.0),
            Unit::Hz,
        ),
        ("eqLowShelf", Curve::Quadratic(20.0, 180.0), Unit::Hz),
        ("eqMidBell", Curve::Quadratic(200.0, 1800.0), Unit::Hz),
        ("eqHighBell", Curve::Quadratic(2000.0, 10000.0), Unit::Hz),
        ("eqLowGain", Curve::Linear(-12.0, 24.0), Unit::Db),
        ("eqMidGain", Curve::Linear(-12.0, 24.0), Unit::Db),
        ("eqHighGain", Curve::Linear(-12.0, 24.0), Unit::Db),
        ("aphexBBTune", Curve::Quadratic(60.0, 252.0), Unit::Hz),
        ("aphexBBDrive", Curve::Linear(0.0, 100.0), Unit::Percent),
        ("aphexAETune", Curve::Quadratic(600.0, 4400.0), Unit::Hz),
        ("aphexAEMix", Curve::Linear(0.0, 100.0), Unit::Percent),
        ("channelPan", Curve::Linear(-100.0, 200.0), Unit::Pan),
    ];

    fn curve(prop: &str) -> Option<(Curve, Unit)> {
        CURVES
            .iter()
            .find(|(p, ..)| *p == prop)
            .map(|&(_, c, u)| (c, u))
    }

    /// The stored 0..1 value in its real unit. `None` for a property with no
    /// calibrated curve.
    ///
    /// ```
    /// use streamerx::dsp::{self, Unit};
    /// let (hz, unit) = dsp::to_unit("hpfFrequency", 0.527_046_263_217_926).unwrap();
    /// assert_eq!(unit, Unit::Hz);
    /// assert!((hz - 70.0).abs() < 0.01);
    /// ```
    pub fn to_unit(prop: &str, v: f64) -> Option<(f64, Unit)> {
        curve(prop).map(|(c, u)| (c.to_real(v), u))
    }

    /// The value to store for a wanted real-world one — the inverse of
    /// [`to_unit`].
    ///
    /// `None` when the property has no curve, **and also when `real` is outside
    /// what the parameter can represent**: the device does not clamp, it accepts
    /// whatever it is given, so refusing here is the only thing standing between
    /// a caller's typo and a silently nonsensical setting.
    ///
    /// ```
    /// use streamerx::dsp;
    /// let v = dsp::from_unit("hpfFrequency", 80.0).unwrap();
    /// assert!((dsp::to_unit("hpfFrequency", v).unwrap().0 - 80.0).abs() < 1e-9);
    /// assert!(dsp::from_unit("hpfFrequency", 5000.0).is_none()); // max is 200 Hz
    /// ```
    pub fn from_unit(prop: &str, real: f64) -> Option<f64> {
        let v = curve(prop)?.0.to_norm(real);
        (v.is_finite() && (-1e-9..=1.0 + 1e-9).contains(&v)).then(|| v.clamp(0.0, 1.0))
    }

    /// `"70.0 Hz"` — the value formatted the way the vendor app shows it.
    pub fn show(prop: &str, v: f64) -> Option<String> {
        let (real, unit) = to_unit(prop, v)?;
        Some(match unit {
            Unit::Pan if real.abs() < 0.5 => "C".to_string(),
            Unit::Pan if real < 0.0 => format!("L {:.0}%", -real),
            Unit::Pan => format!("R {real:.0}%"),
            Unit::Ratio => format!("{real:.1}:1"),
            u => format!("{real:.2} {}", u.suffix()),
        })
    }

    /// The chain, grouped the way the vendor app's seven Advanced pages are.
    ///
    /// The order is the app's paging order, which is also signal order apart
    /// from the exciter: high-pass, de-esser, gate, compressor, EQ, exciter,
    /// pan. Each group's first entry is its on/off switch — the black stompbox
    /// button in the pedal graphic, not the lamp under it.
    pub const CHAIN: &[(&str, &[&str])] = &[
        (
            "high-pass",
            &[
                "hpfOn",
                "hpfFrequency",
                "hpfSlope",
                "hpfLowerOn",
                "hpfHigherOn",
            ],
        ),
        (
            "de-esser",
            &[
                "deesserOn",
                "deesserThreshold",
                "deesserFrequency",
                "deesserRatio",
                "deesserAttack",
                "deesserRelease",
                "deesserGain",
            ],
        ),
        (
            "noise gate",
            &[
                "noiseGateOn",
                "noiseGateThreshold",
                "noiseGateRange",
                "noiseGateAttack",
                "noiseGateHold",
                "noiseGateRelease",
                "noiseGateHysteresis",
            ],
        ),
        (
            "compressor",
            &[
                "compressorOn",
                "compressorThreshold",
                "compressorRatio",
                "compressorAttack",
                "compressorRelease",
                "compressorGain",
            ],
        ),
        (
            "EQ",
            &[
                "eqOn",
                "eqLowOn",
                "eqLowGain",
                "eqLowQ",
                "eqLowShelf",
                "eqMidOn",
                "eqMidGain",
                "eqMidQ",
                "eqMidBell",
                "eqHighOn",
                "eqHighGain",
                "eqHighQ",
                "eqHighBell",
            ],
        ),
        (
            "aphex",
            &[
                "aphexOn",
                "aphexAEMix",
                "aphexAETune",
                "aphexBBDrive",
                "aphexBBTune",
            ],
        ),
        (
            "pan",
            &["channelPanOn", "channelPan", "channelPanL", "channelPanR"],
        ),
    ];
}

/// The VoxLab macros, and what the device derives from them.
///
/// The mic/headset/wireless channels have two editing modes, chosen by
/// `channelAdvancedProcessing`:
///
/// - **off** — VoxLab: three dials, `channelDepth`, `channelSparkle` and
///   `channelPunch`. **The device expands them itself**, pushing the derived
///   parameters back unprompted. A host only writes the dial.
/// - **on** — Advanced: the ten derived parameters are edited directly and the
///   dials are inert. Writing a dial in this mode changes nothing else.
///
/// Turning Advanced **off** makes the device reset the derived parameters, which
/// is what the vendor app warns about ("Disabling Advanced will reset all
/// parameters").
///
/// The formulas below were derived by sweeping each dial through its full range
/// in the vendor app while capturing usbmon, fitting the device's pushes, and
/// then verified by predicting from the host: worst error 1.34e-7 across the
/// ten parameters, i.e. float32 epsilon. Each dial drives a disjoint set.
pub mod voxlab {
    /// The three dials, in the order the CLI and the device both take them.
    ///
    /// Each entry is the display name beside the tree property it writes, so a
    /// caller labelling an error and a caller building writes read the pairing
    /// from one place instead of keeping two positional lists in step.
    pub const DIALS: [(&str, &str); 3] = [
        ("depth", "channelDepth"),
        ("sparkle", "channelSparkle"),
        ("punch", "channelPunch"),
    ];

    /// A dial position: normalised 0..1, like every other value in the tree.
    ///
    /// `None` outside that range, for exactly the reason [`crate::dsp::from_unit`]
    /// refuses — the device does not clamp, it stores whatever it is given and
    /// reads it back verbatim, so refusing here is the only thing between a
    /// caller's typo and a silently nonsensical channel.
    ///
    /// [`punch`] makes that sharper than overshoot: it takes a **square root**,
    /// so a negative dial does not merely exceed the range, it puts a NaN into
    /// `noiseGateRange`. The same square root already refuses out-of-range input
    /// when it is reached the other way, through `from_unit("noiseGateRange", …)`
    /// — this keeps the two paths honest with each other.
    ///
    /// ```
    /// use streamerx::voxlab;
    /// assert_eq!(voxlab::dial(0.6), Some(0.6));
    /// assert!(voxlab::dial(-0.5).is_none());   // would NaN noiseGateRange
    /// assert!(voxlab::dial(2.0).is_none());
    /// ```
    pub fn dial(v: f64) -> Option<f64> {
        (v.is_finite() && (0.0..=1.0).contains(&v)).then_some(v)
    }

    /// `channelDepth` -> EQ gains and Big Bottom drive. `None` if the dial is
    /// out of range; see [`dial`].
    pub fn depth(d: f64) -> Option<[(&'static str, f64); 4]> {
        let d = dial(d)?;
        Some([
            ("eqLowGain", 0.5 + 0.125 * d),
            ("eqMidGain", 0.5 - 0.0625 * d),
            ("eqHighGain", 0.5 + 0.125 * d),
            ("aphexBBDrive", 0.9 * d),
        ])
    }

    /// `channelSparkle` -> Aural Exciter mix. The only parameter it touches.
    pub fn sparkle(s: f64) -> Option<[(&'static str, f64); 1]> {
        let s = dial(s)?;
        Some([("aphexAEMix", 0.9 * s)])
    }

    /// `channelPunch` -> compressor, de-esser and noise gate.
    ///
    /// `noiseGateRange` is the one non-linear term: a square root, residual
    /// 1.8e-8 against the device, where a linear fit is off by 1.3e-2. That
    /// square root is why this refuses a negative dial rather than returning
    /// NaN — see [`dial`].
    pub fn punch(p: f64) -> Option<[(&'static str, f64); 5]> {
        let p = dial(p)?;
        Some([
            ("compressorGain", p / 3.0),
            ("compressorThreshold", 23.0 / 30.0 - (4.0 / 15.0) * p),
            ("deesserThreshold", 7.0 / 12.0 - (1.0 / 12.0) * p),
            ("noiseGateThreshold", 0.25 + p / 6.0),
            ("noiseGateRange", 0.360_555 * p.sqrt()),
        ])
    }

    /// Everything the three dials imply, for a host that wants to predict or
    /// pre-seed Advanced mode with VoxLab-equivalent values. `None` if any dial
    /// is out of range.
    pub fn expand(d: f64, s: f64, p: f64) -> Option<Vec<(&'static str, f64)>> {
        let mut v: Vec<(&str, f64)> = depth(d)?.into();
        v.extend_from_slice(&sparkle(s)?);
        v.extend_from_slice(&punch(p)?);
        Some(v)
    }
}

/// One strip's target state within an audio configuration profile.
pub struct ProfileStrip {
    pub input_id: i32,
    pub link: bool,
    pub stream: f64,
    /// The `"position|anchor"` string; the anchor is always `-1` (MEASURED: the
    /// vendor app has never written anything else).
    pub monitor: &'static str,
}

/// The four fixed profiles, DERIVED from usbmon captures of the vendor app.
///
/// `activeStreamerXMixPreset` selects the profile - 0 Streaming, 1 Presentation,
/// 2 Video Call, 3 Gaming, -1 Custom - but the **device does not apply it**. The
/// app writes the individual levels itself, as deltas from the current state, so
/// a host that only sets the field changes nothing audible. These tables are the
/// absolute states those deltas add up to, and they match RØDE's own prose
/// description of each profile in RØDE's own user guide.
///
/// Custom is deliberately absent: it is whatever mix the user saved, held in the
/// app rather than on the device, so it cannot be reproduced from here.
pub const PROFILES: &[(&str, i32, &[ProfileStrip])] = &[
    (
        "streaming",
        0,
        &[
            ProfileStrip {
                input_id: 0,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 1,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 2,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 11,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 7,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 8,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 9,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
        ],
    ),
    // SMART pads down, so they can drive a slideshow instead of playing sound.
    (
        "presentation",
        1,
        &[
            ProfileStrip {
                input_id: 0,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 1,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 2,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 11,
                link: true,
                stream: 0.0,
                monitor: "0|-1",
            },
            ProfileStrip {
                input_id: 7,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 8,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 9,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
        ],
    ),
    // HDMI silent both ways; USB 1 out of the stream to avoid feedback but still
    // in your ears; USB 2 silent both ways.
    (
        "videocall",
        2,
        &[
            ProfileStrip {
                input_id: 0,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 1,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 2,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 11,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 7,
                link: false,
                stream: 0.0,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 8,
                link: true,
                stream: 0.0,
                monitor: "0|-1",
            },
            ProfileStrip {
                input_id: 9,
                link: true,
                stream: 0.0,
                monitor: "0|-1",
            },
        ],
    ),
    // Game audio (HDMI, USB 1) stays in your ears but out of the stream; USB 2,
    // the chat, goes both ways.
    (
        "gaming",
        3,
        &[
            ProfileStrip {
                input_id: 0,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 1,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 2,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 11,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 7,
                link: false,
                stream: 0.0,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 8,
                link: false,
                stream: 0.0,
                monitor: "0.71|-1",
            },
            ProfileStrip {
                input_id: 9,
                link: true,
                stream: 0.71,
                monitor: "0.71|-1",
            },
        ],
    ),
];

// -------------------------------------------------- device configuration
//
// The vendor app's gear icon reaches two pages, and between them they hold
// everything it can say or do about the unit itself.
//
//   Device Configuration | Streamer X   a "Buttons" brightness slider with TWO
//                                       thumbs, plus Reset Device and Device
//                                       Information
//   Settings (app-level)                Available Firmware, Factory Reset,
//                                       Monitor Out, Local Recordings,
//                                       App Version, Optional Firmware Updates
//
// CAPTURED 2026-08-21 with usbmon while driving the app in a Windows VM. All
// three of the device-side functions are ordinary ValueTree writes; there is no
// special opcode and no handshake.

pub const TYPE_GUI: &str = "GUI";
pub const TYPE_SYSTEM: &str = "SYSTEM";
pub const TYPE_BUILD: &str = "BUILD";

/// Brightness of a button LED while it is lit. CAPTURED: the right-hand thumb
/// of the app's Buttons slider writes this, as an int32. MEASURED against the
/// panel: with this at 8 and the unlit level at 255, a muted (red) mic mute pad
/// was "barely visible" while the other seven pads stayed bright.
pub const PROP_ACTIVE_BRIGHTNESS: &str = "activeButtonsBrightness";
/// Brightness of a button LED while it is unlit. CAPTURED: the left-hand thumb.
/// MEASURED against the panel: 0 darkened all eight pads - the six SMART pads
/// plus mic mute and video cut - and 255 lit them brighter than their resting
/// glow.
pub const PROP_INACTIVE_BRIGHTNESS: &str = "inactiveButtonsBrightness";
/// Factory reset. CAPTURED: writing `true` is the entire operation — the app's
/// Reset Device button produces exactly one message and nothing else.
pub const PROP_RESET_DEVICE: &str = "updateResetDeviceRequested";

/// The top of the brightness scale, MEASURED: dragging the app's thumb past the
/// right end of the track stops at 255.
pub const BRIGHTNESS_MAX: i32 = 255;
/// The bottom of the range the *app* will send, MEASURED: its left thumb stops
/// at 8, twice, and dragging further emits nothing. The device itself takes 0
/// (and 300, and -1 — it stores any int without complaint), so 8 is the vendor
/// app's floor, not the hardware's.
///
/// The app's slider is also quantised: static analysis of the binary reports
/// `setRange(8.0, 255.0, 2.55)`, a hundred-stop scale, and 60 of the 62 distinct
/// values captured from two drags sit exactly on `round(8 + 2.55n)` — the next
/// best interval in a 2.00..4.00 sweep misses 19. Nothing here quantises,
/// because nothing needs to: the device takes every integer in between.
pub const BRIGHTNESS_APP_MIN: i32 = 8;
/// What a factory-reset device holds, MEASURED by reading it straight after a
/// reset. Note this is NOT the 39 that a device which has met the app may show.
pub const BRIGHTNESS_FACTORY: (i32, i32) = (255, 64);

/// The preamp's range in dB, 1 dB a step.
///
/// **MEASURED on the combo jack**, in both mic and instrument mode, by walking
/// the vendor app's +/- buttons to both stops and counting the writes: 170
/// clicks produced exactly 134, with surplus clicks emitting nothing once at a
/// limit. Matches RØDE's published spec.
///
/// **INFERRED for the headset and wireless preamps.** They have their own gain
/// rows and the app's Level control moves them the same way, but neither was
/// walked to its stops — and on wireless the app shows no Level control at all
/// unless a transmitter is paired, so which field a paired one uses is itself
/// unverified. Applying this range there assumes the three preamps share it.
pub const GAIN_MIN_DB: i32 = 0;
/// The top of the preamp range; see [`GAIN_MIN_DB`].
pub const GAIN_MAX_DB: i32 = 76;

/// The host PC's `inputId`, which the vendor app labels "USB 1".
///
/// Its **stream send** is the hardware loopback: at the factory `0.71`, so the
/// device folds the host's own playback back into its capture stream, and
/// zeroing it is the fix. Anything that writes stream sends wholesale — a mix
/// profile, the vendor app, a factory reset — puts it back.
pub const HOST_INPUT_ID: i32 = 7;

/// The gain to write for a wanted dB value — `None` outside [`GAIN_MIN_DB`]
/// ..= [`GAIN_MAX_DB`].
///
/// **The device enforces nothing here.** Writing 1000 or −1000 to either gain
/// field is accepted and reads back verbatim, with no clamping whatsoever, so a
/// read-back tells a caller nothing about what the preamp actually did. This is
/// the same refusal [`dsp::from_unit`] makes, for the same reason.
///
/// ```
/// use streamerx::gain_db;
/// assert_eq!(gain_db(24), Some(24));
/// assert!(gain_db(100).is_none());
/// assert!(gain_db(-1).is_none());
/// ```
pub fn gain_db(db: i32) -> Option<i32> {
    (GAIN_MIN_DB..=GAIN_MAX_DB).contains(&db).then_some(db)
}

/// Everything the vendor app's Device Information panel shows, and the two
/// identifiers it does not.
///
/// MEASURED: opening that panel produces **zero** USB traffic. Every field is
/// read out of the tree the device pushed at HELLO, so this is a pure function
/// of a dump.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// `SYSTEM.systemFirmwareVersion` — the app's "Firmware Version".
    pub firmware: String,
    /// `SYSTEM.systemSerialNumber` — the app's "Serial Number".
    pub serial: String,
    /// `BUILD.buildMixerVersion` + `'#'` + `BUILD.buildMixerModulesGitSha`,
    /// which is exactly how the app composes its "Mixer Build" line.
    pub mixer_build: String,
    /// `SYSTEM.boardType`. 2 on this Streamer X. Not shown by the app, and the
    /// mapping from number to product is UNRESOLVED.
    pub board_type: Option<i32>,
    /// `SYSTEM.systemName`, empty on this unit. Not shown by the app.
    pub name: String,
}

/// First **non-empty** value of `prop` across every row of `ty`.
///
/// Not `TYPE{0}`. MEASURED: for eleven singleton types the vendor app leaves a
/// second, blank copy which sorts FIRST in document order, so row 0 is the empty
/// one — the 240-child tree's `BUILD{0}` has `buildMixerVersion: ""` at raw 52
/// while the real `"40aef380"` is at raw 226. See `current-model.md` §14.4a.
///
/// Only safe for a field that is never legitimately empty. `systemName` IS
/// legitimately empty on this unit, and reads as absent through this — which is
/// the same answer either way, but for the wrong reason.
fn first_str(tree: &Node, ty: &str, prop: &str) -> Option<String> {
    for i in tree.table(ty) {
        let v = match tree.children.get(i)?.get(prop) {
            Some(Value::Str(s)) => s.clone(),
            Some(v) => v.to_json(),
            None => continue,
        };
        if !v.is_empty() {
            return Some(v);
        }
    }
    None
}

/// The `BUILD` row that actually describes a build: the first one whose
/// `buildMixerVersion` is non-empty.
///
/// Both fields must come from the SAME row. Searching for each independently
/// looks equivalent and is not: given a blank-versioned row followed by a real
/// one, it would splice `""`'s successor with the other row's SHA and report a
/// build string that describes nothing. MEASURED that such a row exists — the
/// 240-child tree's `BUILD{0}` is blank in both fields, which is exactly the
/// case where the bug hides.
fn build_row(tree: &Node) -> Option<&Node> {
    tree.table(TYPE_BUILD).into_iter().find_map(|i| {
        let n = tree.children.get(i)?;
        match n.get("buildMixerVersion") {
            Some(Value::Str(s)) if !s.is_empty() => Some(n),
            _ => None,
        }
    })
}

/// Gather [`DeviceInfo`] from a dump.
pub fn device_info(tree: &Node) -> DeviceInfo {
    let build = build_row(tree);
    let field = |k: &str| match build.and_then(|n| n.get(k)) {
        Some(Value::Str(s)) => s.clone(),
        Some(v) => v.to_json(),
        None => String::new(),
    };
    let version = field("buildMixerVersion");
    let sha = field("buildMixerModulesGitSha");
    DeviceInfo {
        firmware: first_str(tree, TYPE_SYSTEM, "systemFirmwareVersion").unwrap_or_default(),
        serial: first_str(tree, TYPE_SYSTEM, "systemSerialNumber").unwrap_or_default(),
        mixer_build: if version.is_empty() && sha.is_empty() {
            String::new()
        } else {
            format!("{version}#{sha}")
        },
        board_type: tree
            .table(TYPE_SYSTEM)
            .first()
            .and_then(|&i| tree.children.get(i))
            .and_then(|n| n.get("boardType"))
            .and_then(|v| match v {
                Value::Int(i) => Some(*i),
                _ => None,
            }),
        name: first_str(tree, TYPE_SYSTEM, "systemName").unwrap_or_default(),
    }
}

/// The two button-LED brightnesses, `(active, inactive)`, as the device holds
/// them. `None` for a field the tree does not carry.
pub fn brightness(tree: &Node) -> (Option<i32>, Option<i32>) {
    let n = tree
        .table(TYPE_GUI)
        .first()
        .and_then(|&i| tree.children.get(i));
    let get = |p: &str| match n.and_then(|n| n.get(p)) {
        Some(Value::Int(i)) => Some(*i),
        _ => None,
    };
    (get(PROP_ACTIVE_BRIGHTNESS), get(PROP_INACTIVE_BRIGHTNESS))
}

pub fn input_label(input_id: i32) -> &'static str {
    match input_id {
        0 => "mic/instrument",
        1 => "headset",
        2 => "wireless mic",
        7 => "USB 1 (PC)",
        8 => "HDMI",
        9 => "USB 2",
        11 => "SMART pads",
        -1 => "(unused)",
        _ => "?",
    }
}

/// One row of the mixer, already resolved to raw indices for this session.
#[derive(Debug, Clone)]
pub struct Strip {
    pub channel: usize,
    pub input_id: i32,
    /// Raw child index of the `STREAMERXSTREAMMIX` node, if the table has such
    /// a row. Valid for this session only.
    pub stream: Option<usize>,
    /// Raw child index of the monitor `MIX` cell, if the input has one. Valid
    /// for this session only.
    pub monitor: Option<usize>,
    pub stream_level: Option<f64>,
    pub monitor_level: Option<String>,
}

impl Strip {
    pub fn label(&self) -> &'static str {
        input_label(self.input_id)
    }
    /// Where the strip sits in the front-panel row, left to right.
    pub fn strip_number(&self) -> Option<usize> {
        STRIP_ORDER
            .iter()
            .position(|&i| i == self.input_id)
            .map(|i| i + 1)
    }

    /// Is this a real mixer strip, i.e. one the vendor app actually addresses?
    ///
    /// MEASURED 2026-08-20 by capturing every fader move in RØDE Connect: the
    /// app writes stream sends on channels 0..=6 and nothing else. `CHANNEL{9}`
    /// carries `channelInputSource = 9`, duplicating channel 6, so it *looks*
    /// like a second USB 2 row and resolves to the same monitor cell — but its
    /// stream send (a different node) is one the device never uses. Printing it
    /// as "USB 2" invited writes to a node that does nothing.
    pub fn is_live(&self) -> bool {
        self.channel < 7 && self.input_id >= 0
    }
}

/// Resolve the whole mixer: one [`Strip`] per row of the `CHANNEL` table, not
/// one per front-panel strip. MEASURED: ten rows, of which eight hold an input
/// id other than `-1` — row 9 repeats row 6's id 9, so the eight rows cover
/// seven distinct inputs. Why the device keeps the duplicate is UNRESOLVED.
pub fn strips(tree: &Node) -> Vec<Strip> {
    (0..tree.table(TYPE_CHANNEL).len())
        .map(|channel| {
            let input_id = channel_input(tree, channel).unwrap_or(-1);
            let stream = stream_path(tree, channel)
                .ok()
                .and_then(|p| p.first().copied());
            let monitor = monitor_path(tree, input_id)
                .ok()
                .and_then(|p| p.first().copied());
            Strip {
                channel,
                input_id,
                stream,
                monitor,
                stream_level: stream
                    .and_then(|i| tree.children.get(i))
                    .and_then(|n| n.get(PROP_STREAM_LEVEL))
                    .and_then(|v| match v {
                        Value::Double(d) => Some(*d),
                        _ => None,
                    }),
                monitor_level: monitor
                    .and_then(|i| tree.children.get(i))
                    .and_then(|n| n.get(PROP_MONITOR_LEVEL))
                    .and_then(|v| match v {
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    }),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The addresses the mixer hands out, against the layout of a power-cycled
    /// device. One of these is a measurement; the rest are what the same
    /// arithmetic predicts from it, and are marked as such.
    #[test]
    fn mixer_matches_measured_addresses() {
        let t = vt::fixture_root();
        assert_eq!(t.children.len(), 233);

        // MEASURED. The host PC is channel 4, input 7: zeroing raw 196 dropped
        // a 440 Hz tone playing through the PC by 29.89 dB, and zeroing each of
        // the other eleven stream rows moved it by -0.02 dB.
        assert_eq!(stream_path(&t, 4).unwrap(), vec![196]);
        assert_eq!(channel_input(&t, 4), Some(7));
        // MEASURED, read straight out of the tree.
        assert_eq!(channel_input(&t, 5), Some(8));
        assert_eq!(channel_input(&t, 0), Some(0));

        // DERIVED from the row rule the same experiment established. The mic is
        // channel 0, so its stream send is row 0 — raw 48, one of the two nodes
        // the retired insertion rule threw away.
        assert_eq!(stream_path(&t, 0).unwrap(), vec![48]);
        // INFERRED from MIX_ROW_STRIDE. Raw 147 was measured as input 7's
        // monitor fader in the mutated 240-child tree, where it is document
        // position 71; row 70 = 7 * 10 is raw 143 on a power-cycled device.
        assert_eq!(monitor_path(&t, 7).unwrap(), vec![143]);
        // INFERRED. Row 0 is the mic's monitor cell only because the stride
        // says so; no listening test was run on it.
        assert_eq!(monitor_path(&t, 0).unwrap(), vec![49]);
    }

    #[test]
    fn strips_resolve_every_channel() {
        let t = vt::fixture_root();
        let s = strips(&t);
        assert_eq!(s.len(), 10, "one row per CHANNEL row, not one per strip");
        assert_eq!(s[4].input_id, 7);
        assert_eq!(
            s[4].stream,
            Some(196),
            "MEASURED: zeroing raw 196 silences the PC"
        );
        assert_eq!(s[4].monitor, Some(143));
        assert_eq!(s[4].label(), "USB 1 (PC)");
        assert_eq!(
            s[4].strip_number(),
            Some(6),
            "USB 1 is the 6th strip, not the 5th"
        );
        assert_eq!(s[5].strip_number(), Some(5), "HDMI is the 5th");
        // MEASURED: the app addresses channels 0..=6 only. Channel 9 repeats
        // channel 6's input id and must not be offered as a strip.
        assert!(s[6].is_live(), "channel 6 (USB 2) is a real strip");
        assert!(
            !s[9].is_live(),
            "channel 9 duplicates USB 2 and is not a strip"
        );
        assert_eq!(
            s[9].input_id, 9,
            "the duplicate id is what makes it dangerous"
        );
    }

    /// The add-child message, pinned to the exact 24 bytes captured off the
    /// wire on 2026-08-21 when the RØDECaster App met a factory-reset device
    /// and found `SIPPHONEBOOKARRAY` missing.
    #[test]
    fn add_child_matches_the_captured_bytes() {
        const CAPTURED: [u8; 24] = [
            0x03, 0x00, 0x01, 0xdd, b'S', b'I', b'P', b'P', b'H', b'O', b'N', b'E', b'B', b'O',
            b'O', b'K', b'A', b'R', b'R', b'A', b'Y', 0x00, 0x00, 0x00,
        ];
        let want = Node {
            name: "SIPPHONEBOOKARRAY".into(),
            props: vec![],
            children: vec![],
        };

        match decode_message(&CAPTURED) {
            Event::AddChild {
                parent,
                index,
                node,
            } => {
                assert!(parent.is_empty(), "0 levels means the parent is the root");
                // The device had 221 children, so 221 appends.
                assert_eq!(index, 221);
                assert_eq!(node, want);
            }
            other => panic!("decoded as {other:?}, not an AddChild"),
        }
        assert_eq!(encode_add_child(&[], 221, &want), CAPTURED);
    }

    /// A truncated add-child must not become a half-built node. The reader is
    /// self-delimiting, so anything that does not land on the end of the body
    /// means a lost report.
    #[test]
    fn a_short_add_child_is_not_decoded() {
        let mut short = encode_add_child(
            &[],
            3,
            &Node {
                name: "X".into(),
                props: vec![("a".into(), Value::Int(1))],
                children: vec![],
            },
        );
        short.pop();
        assert!(matches!(
            decode_message(&short),
            Event::Unknown { msg_type: 0x03, .. }
        ));
    }

    /// `device_info` must not read `BUILD{0}`.
    ///
    /// MEASURED: the 240-child tree carried two BUILD rows and the first was
    /// blank, so row 0 would report a device with no mixer build at all.
    #[test]
    fn device_info_skips_a_blank_build_row() {
        let build = |ver: &str, sha: &str| Node {
            name: TYPE_BUILD.into(),
            props: vec![
                ("buildMixerVersion".into(), Value::Str(ver.into())),
                ("buildMixerModulesGitSha".into(), Value::Str(sha.into())),
            ],
            children: vec![],
        };
        let root = Node {
            name: "Rodecaster".into(),
            props: vec![],
            children: vec![
                // A blank VERSION with a plausible SHA beside it. Searching the
                // two fields independently would splice this row's successor
                // with this row's SHA; both must come from the populated row.
                build("", "deadbeef"),
                Node {
                    name: TYPE_SYSTEM.into(),
                    props: vec![
                        ("systemFirmwareVersion".into(), Value::Str("1.2.1".into())),
                        (
                            "systemSerialNumber".into(),
                            Value::Str("HT0000000-00".into()),
                        ),
                        ("boardType".into(), Value::Int(2)),
                        ("systemName".into(), Value::Str(String::new())),
                    ],
                    children: vec![],
                },
                build("40aef380", "b18bc54b"),
            ],
        };
        let i = device_info(&root);
        assert_eq!(
            i.mixer_build, "40aef380#b18bc54b",
            "row 0 is blank; row 1 is the real one"
        );
        assert_eq!(i.firmware, "1.2.1");
        assert_eq!(i.serial, "HT0000000-00");
        assert_eq!(i.board_type, Some(2));
        assert_eq!(
            i.name, "",
            "systemName is empty on this unit and stays empty"
        );
    }

    /// The two brightness properties, read off the single GUI node.
    #[test]
    fn brightness_reads_the_gui_node() {
        let root = Node {
            name: "Rodecaster".into(),
            props: vec![],
            children: vec![Node {
                name: TYPE_GUI.into(),
                props: vec![
                    (PROP_INACTIVE_BRIGHTNESS.into(), Value::Int(64)),
                    (PROP_ACTIVE_BRIGHTNESS.into(), Value::Int(255)),
                ],
                children: vec![],
            }],
        };
        // Factory values, MEASURED straight after a reset.
        assert_eq!(brightness(&root), (Some(255), Some(64)));
        assert_eq!(BRIGHTNESS_FACTORY, (255, 64));
        assert_eq!(
            brightness(&Node {
                name: "Rodecaster".into(),
                props: vec![],
                children: vec![]
            }),
            (None, None),
            "a tree with no GUI node reports absence, not a default"
        );
    }

    /// Every default-value check published in `docs/dsp.md`, pinned.
    ///
    /// Each is a parameter's factory value and the number the vendor app shows
    /// for it — a value nobody chose for the test, which is what makes them
    /// worth pinning. If a curve here ever drifts from the note, one of the two
    /// is wrong and this says so.
    #[test]
    fn unit_curves_reproduce_the_apps_own_readouts() {
        let at = |prop: &str, v: f64| dsp::to_unit(prop, v).expect(prop).0;
        let close = |got: f64, want: f64, tol: f64, what: &str| {
            assert!((got - want).abs() < tol, "{what}: got {got}, want {want}");
        };

        close(
            at("hpfFrequency", 0.527_046_263_217_926),
            70.0,
            0.05,
            "hpf 70 Hz",
        );
        for (v, want) in [
            (0.0, 6.0),
            (1.0 / 3.0, 12.0),
            (2.0 / 3.0, 18.0),
            (1.0, 24.0),
        ] {
            close(at("hpfSlope", v), want, 0.01, "hpf slope");
        }

        close(
            at("noiseGateThreshold", 0.25),
            -45.0,
            0.01,
            "gate threshold",
        );
        close(
            at("noiseGateAttack", 0.619_280_338_287_353_5),
            30.0,
            0.05,
            "gate attack",
        );
        close(at("noiseGateHold", 0.0), 50.0, 0.01, "gate hold");
        close(
            at("noiseGateRelease", 0.375_803_679_227_829),
            200.0,
            0.5,
            "gate release",
        );
        close(at("noiseGateRange", 0.30), -16.3, 0.05, "gate range");
        close(
            at("noiseGateHysteresis", 0.20),
            20.0,
            0.01,
            "gate hysteresis",
        );

        close(
            at("compressorThreshold", 2.0 / 3.0),
            -20.0,
            0.01,
            "comp threshold",
        );
        close(
            at("compressorRatio", 0.408_248_305_320_739_75),
            2.0,
            0.01,
            "comp ratio",
        );
        close(
            at("compressorAttack", 0.422_549_009_323_120_1),
            0.70,
            0.01,
            "comp attack",
        );
        close(
            at("compressorRelease", 0.389_029_949_903_488_16),
            21.0,
            0.05,
            "comp release",
        );
        close(
            at("compressorGain", 0.222_222_223_877_906_8),
            2.0,
            0.01,
            "comp gain",
        );

        close(
            at("deesserRatio", 0.471_404_522_657_394_4),
            3.0,
            0.01,
            "deess ratio",
        );
        close(
            at("deesserAttack", 0.422_549_009_323_120_1),
            0.70,
            0.01,
            "deess attack",
        );
        // The de-esser's release is the GATE's curve, not the compressor's:
        // the same stored value reads 210 ms here and 21 ms there.
        close(
            at("deesserRelease", 0.389_029_949_903_488_16),
            210.0,
            0.5,
            "deess release",
        );
        close(at("deesserGain", 0.0), 0.0, 0.01, "deess gain");
        close(
            at("deesserFrequency", 0.755_928_933_620_452_9),
            4815.9,
            0.5,
            "deess freq",
        );
        // MEASURED on CHANNEL{1}, where the app displayed exactly 5000.00 Hz —
        // the curve was fitted on CHANNEL{0} and predicts a different channel.
        close(
            at("deesserFrequency", 0.773_976_027_965_545_7),
            5000.0,
            0.5,
            "deess freq ch1",
        );

        close(at("eqLowShelf", 2.0 / 3.0), 100.0, 0.05, "eq low shelf");
        close(at("eqMidBell", 1.0 / 3.0), 400.0, 0.5, "eq mid bell");
        close(
            at("eqHighBell", 0.894_427_180_290_222_2),
            10000.0,
            1.0,
            "eq high bell",
        );
        close(at("eqLowGain", 0.59375), 2.25, 0.01, "eq low gain");
        close(at("eqMidGain", 0.453125), -1.125, 0.01, "eq mid gain");

        close(
            at("aphexBBTune", 0.345_032_781_362_533_57),
            90.0,
            0.05,
            "bb tune",
        );
        close(at("aphexBBDrive", 0.675), 67.5, 0.01, "bb drive");
        close(
            at("aphexAETune", 0.811_844_170_093_536_4),
            3500.0,
            0.5,
            "ae tune",
        );
        close(at("aphexAEMix", 0.72), 72.0, 0.01, "ae mix");

        assert_eq!(dsp::show("channelPan", 0.5).as_deref(), Some("C"));
        assert_eq!(dsp::show("channelPan", 0.0).as_deref(), Some("L 100%"));
        assert_eq!(dsp::show("channelPan", 1.0).as_deref(), Some("R 100%"));
        assert_eq!(dsp::to_unit("eqLowQ", 0.5), None, "no calibrated curve");
    }

    /// `from_unit` must invert `to_unit` and must refuse what the parameter
    /// cannot represent. The device clamps nothing — it stores whatever it is
    /// handed — so this refusal is the only guard a caller gets.
    #[test]
    fn from_unit_inverts_and_refuses_out_of_range() {
        for &(prop, v) in &[
            ("hpfFrequency", 0.3_f64),
            ("compressorRatio", 0.8),
            ("compressorRelease", 0.4),
            ("noiseGateRange", 0.65),
            ("deesserFrequency", 0.9),
            ("eqHighGain", 0.1),
            ("channelPan", 0.25),
        ] {
            let real = dsp::to_unit(prop, v).unwrap().0;
            let back =
                dsp::from_unit(prop, real).unwrap_or_else(|| panic!("{prop} rejected own value"));
            assert!((back - v).abs() < 1e-9, "{prop}: {v} -> {real} -> {back}");
        }

        // 20..200 Hz is the whole high-pass range; the gate bottoms out at -100 dB.
        assert!(dsp::from_unit("hpfFrequency", 20.0).is_some());
        assert!(dsp::from_unit("hpfFrequency", 200.0).is_some());
        assert!(dsp::from_unit("hpfFrequency", 19.0).is_none());
        assert!(dsp::from_unit("hpfFrequency", 201.0).is_none());
        assert!(dsp::from_unit("noiseGateRange", -100.0).is_some());
        assert!(dsp::from_unit("noiseGateRange", -101.0).is_none());
        assert!(dsp::from_unit("nosuchparameter", 1.0).is_none());
    }

    /// The VoxLab formulas, pinned against the device.
    ///
    /// These numbers came from sweeping each dial in the vendor app with usbmon
    /// capturing, then predicting from the host and comparing: worst error
    /// 1.34e-7 over the ten derived parameters, which is float32 epsilon. The
    /// device performs this expansion itself whenever Advanced is off.
    #[test]
    fn voxlab_matches_the_device() {
        // Sampled straight out of the verification run.
        let e = voxlab::expand(0.35, 0.80, 0.45).unwrap();
        let get = |k: &str| e.iter().find(|(n, _)| *n == k).unwrap().1;
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(close(get("eqLowGain"), 0.543_750));
        assert!(close(get("eqMidGain"), 0.478_125));
        assert!(close(get("eqHighGain"), 0.543_750));
        assert!(close(get("aphexBBDrive"), 0.315_000));
        assert!(close(get("aphexAEMix"), 0.720_000));
        assert!(close(get("compressorGain"), 0.150_000));
        assert!(close(get("compressorThreshold"), 0.646_667));
        assert!(close(get("deesserThreshold"), 0.545_833));
        assert!(close(get("noiseGateThreshold"), 0.325_000));
        // the one non-linear term
        assert!(close(get("noiseGateRange"), 0.241_868));

        let e2 = voxlab::expand(0.90, 0.25, 0.95).unwrap();
        let get2 = |k: &str| e2.iter().find(|(n, _)| *n == k).unwrap().1;
        assert!(close(get2("aphexBBDrive"), 0.810_000));
        assert!(close(get2("aphexAEMix"), 0.225_000));
        assert!(close(get2("noiseGateRange"), 0.351_426));
        assert!(close(get2("compressorThreshold"), 0.513_333));

        // Each dial drives a disjoint set - CAPTURED, one sweep per dial.
        assert_eq!(voxlab::depth(0.5).unwrap().len(), 4);
        assert_eq!(voxlab::sparkle(0.5).unwrap().len(), 1);
        assert_eq!(voxlab::punch(0.5).unwrap().len(), 5);
        assert_eq!(voxlab::expand(0.5, 0.5, 0.5).unwrap().len(), 10);
    }

    /// The sibling of [`from_unit_inverts_and_refuses_out_of_range`]: the dials
    /// refuse what they cannot represent instead of producing nonsense.
    ///
    /// `punch` is the one that matters. It takes a square root, so a negative
    /// dial does not overshoot the range — it puts a NaN into `noiseGateRange`,
    /// and NaN written to the device is a channel nobody can reason about. The
    /// same square root reached the other way, through
    /// `from_unit("noiseGateRange", …)`, has refused out-of-range input all
    /// along; this keeps the two paths consistent.
    #[test]
    fn voxlab_dials_refuse_out_of_range() {
        assert_eq!(voxlab::dial(0.0), Some(0.0));
        assert_eq!(voxlab::dial(1.0), Some(1.0));
        assert_eq!(voxlab::dial(0.6), Some(0.6));
        for bad in [-0.5, -1e-9, 1.000_001, 2.0, f64::NAN, f64::INFINITY] {
            assert!(voxlab::dial(bad).is_none(), "dial({bad}) should refuse");
            assert!(voxlab::depth(bad).is_none());
            assert!(voxlab::sparkle(bad).is_none());
            assert!(voxlab::punch(bad).is_none());
            assert!(voxlab::expand(bad, 0.5, 0.5).is_none(), "depth position");
            assert!(voxlab::expand(0.5, bad, 0.5).is_none(), "sparkle position");
            assert!(voxlab::expand(0.5, 0.5, bad).is_none(), "punch position");
        }
        // Nothing a valid dial produces is itself out of the 0..1 the tree
        // holds, so validating the input is enough.
        for d in [0.0, 0.25, 0.5, 0.75, 1.0] {
            for (name, v) in voxlab::expand(d, d, d).unwrap() {
                assert!((0.0..=1.0).contains(&v), "{name} = {v} at dial {d}");
            }
        }
    }

    /// The preamp range is published as a pair of consts AND enforced, so the
    /// number and its rule cannot drift apart.
    #[test]
    fn gain_db_refuses_out_of_range() {
        assert_eq!(gain_db(GAIN_MIN_DB), Some(0));
        assert_eq!(gain_db(GAIN_MAX_DB), Some(76));
        assert_eq!(gain_db(24), Some(24));
        assert!(gain_db(GAIN_MIN_DB - 1).is_none());
        assert!(gain_db(GAIN_MAX_DB + 1).is_none());
        assert!(gain_db(1000).is_none());
    }

    /// The display names and the properties they write travel together, so a
    /// caller labelling an error and a caller building writes cannot disagree
    /// about which dial is which.
    #[test]
    fn voxlab_dials_pair_names_with_properties() {
        assert_eq!(
            voxlab::DIALS,
            [
                ("depth", "channelDepth"),
                ("sparkle", "channelSparkle"),
                ("punch", "channelPunch"),
            ]
        );
    }

    /// The profile tables were VERIFIED against the vendor app: each was applied
    /// from here, then clicked in RØDE Connect, and the resulting trees compared
    /// field by field. All four matched exactly. These assertions guard the
    /// shape so a careless edit cannot silently drop a strip.
    #[test]
    fn profiles_cover_every_strip() {
        assert_eq!(
            PROFILES.len(),
            4,
            "streaming, presentation, videocall, gaming"
        );
        for (name, id, strips) in PROFILES {
            assert_eq!(strips.len(), 7, "{name} must set all seven strips");
            let mut ids: Vec<i32> = strips.iter().map(|s| s.input_id).collect();
            ids.sort();
            assert_eq!(
                ids,
                vec![0, 1, 2, 7, 8, 9, 11],
                "{name} covers the seven inputs"
            );
            assert!((0..=3).contains(id), "{name} has a real preset id");
        }
        // The two that carry the routing trick: game/call audio audible but not
        // streamed, which only works because those strips are unlinked.
        for name in ["videocall", "gaming"] {
            let (_, _, strips) = PROFILES.iter().find(|(n, _, _)| *n == name).unwrap();
            let usb1 = strips.iter().find(|s| s.input_id == 7).unwrap();
            assert!(!usb1.link, "{name}: USB 1 must be unlinked");
            assert_eq!(usb1.stream, 0.0, "{name}: USB 1 out of the stream");
            assert_eq!(usb1.monitor, "0.71|-1", "{name}: USB 1 still in the ears");
        }
    }

    #[test]
    fn strips_resolve_raw_indices() {
        let t = vt::fixture_root();
        let s = strips(&t);
        // Channel 0 is the mic, row 0 of both tables: raw 48 and raw 49, the
        // pair the retired insertion rule dropped. Both hold a real level.
        assert_eq!(s[0].stream, Some(48));
        assert_eq!(s[0].monitor, Some(49));
        assert_eq!(s[0].stream_level, Some(0.71));
        assert_eq!(s[0].monitor_level.as_deref(), Some("0.71|-1"));
        // An unused chain has a stream send but no input, so no monitor cell.
        assert_eq!(s[7].input_id, -1);
        assert_eq!(s[7].stream, Some(199));
        assert_eq!(s[7].monitor, None);
        assert!(monitor_path(&t, -1).is_err());
        // Row 9 repeats row 6's input id, so eight of the ten rows hold one.
        assert_eq!(s[9].input_id, 9);
        assert_eq!(s.iter().filter(|s| s.input_id >= 0).count(), 8);
    }

    #[test]
    fn monitor_level_is_a_string_with_the_anchor() {
        assert_eq!(monitor_level("0.5"), Value::Str("0.5|-1".into()));
        // The user's text survives: 0 does not become 0 through an f64.
        assert_eq!(monitor_level("0.00"), Value::Str("0.00|-1".into()));
        assert_eq!(monitor_position(&Value::Str("0.71|-1".into())), Some(0.71));
        assert_eq!(monitor_position(&Value::Bool(true)), None);
    }

    /// The write the mixer commands emit must be the same bytes as `set`.
    #[test]
    fn monitor_write_is_one_plain_property_frame() {
        let t = vt::fixture_root();
        let path = monitor_path(&t, 7).unwrap();
        let got = encode_property(&path, PROP_MONITOR_LEVEL, &monitor_level("0.5"));
        assert_eq!(path, vec![143]);
        let want = {
            // MSG_PROPERTY, one path level, child 143, prop, string var.
            let mut v = vec![0x01u8, 0x01, 0x01, 0x01, 0x8f];
            v.extend_from_slice(b"mixLevelWithAnchor\0");
            v.extend_from_slice(&[0x01, 0x08, 0x05]);
            v.extend_from_slice(b"0.5|-1\0");
            v
        };
        assert_eq!(vt::hex(&got), vt::hex(&want));
    }

    /// Byte-for-byte reproduction of a frame the RØDECaster App sent on connect:
    /// CHANNEL #37 -> channelAdvancedProcessing = true.
    #[test]
    fn matches_captured_app_frame() {
        let got = encode_property(&[37], "channelAdvancedProcessing", &Value::Bool(true));
        let want = {
            let mut v = vec![0x01u8, 0x01, 0x01, 0x01, 0x25];
            v.extend_from_slice(b"channelAdvancedProcessing\0");
            v.extend_from_slice(&[0x01, 0x01, 0x02]);
            v
        };
        assert_eq!(vt::hex(&got), vt::hex(&want));
    }

    /// The second worked example in docs/protocol.md. The raw index in it is
    /// quoted as dated evidence from the session it was captured in — this test
    /// pins the frame's bytes, not an address.
    #[test]
    fn loopback_frame_matches_doc() {
        let got = encode_property(&[183], "streammixmixLevel", &Value::Double(0.0));
        assert_eq!(got.len(), 34, "body length should be 0x22");
        assert_eq!(&got[..5], &[0x01, 0x01, 0x01, 0x01, 0xb7]);
        assert_eq!(
            &got[got.len() - 11..],
            &[0x01, 0x09, 0x04, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn property_roundtrip() {
        let b = encode_property(&[185], "streammixmixLevel", &Value::Double(0.0));
        match decode_message(&b) {
            Event::Property { path, prop, value } => {
                assert_eq!(path, vec![185]);
                assert_eq!(prop, "streammixmixLevel");
                assert_eq!(value, Value::Double(0.0));
            }
            other => panic!("{other:?}"),
        }
    }
}
