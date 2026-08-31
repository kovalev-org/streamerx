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
//! The device pushes every change **it** makes for itself — a gain knob turned,
//! the mute button pressed, the ten parameters it derives from a VoxLab dial.
//! Hold one [`Streamer`] open and pump it; each call returns the events it
//! applied and leaves [`Streamer::tree`] current.
//!
//! What the device does **not** push is a write made by anyone else, including
//! you. MEASURED 2026-09-01: a session held open across two
//! `channelBypassProcessing` writes from a second process received four full
//! trees and not one [`Event::Property`]. Those four were only the trees the
//! *writing* process's own HELLOs caused, which `usbhid` hands to every open
//! `hidraw` reader — an accident of the Linux stack, not notification. Do not
//! build on it: a program that holds one long session, as the vendor
//! application does, never produces them.
//!
//! So pumping tracks the **hardware**, not the device's state. A monitor that
//! must also see the vendor app, another process or a second tab has to ask,
//! by calling [`Streamer::sync`] on a timer — it folds into the same cache, and
//! [`Node`] is [`PartialEq`], so comparing against the tree you already held is
//! how you find out whether anything moved. A HELLO and the ~62 KB tree that
//! answers it measure about 180 ms, which is what sets a sensible interval;
//! the web GUI re-reads every two seconds.
//!
//! Pumping this often is safe — see the note on holding the handle open below.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::time::{Duration, Instant};
//! use streamerx::{Event, Streamer};
//! let mut dev = Streamer::open_default()?;
//! let mut known = dev.sync()?;
//! let mut last_read = Instant::now();
//! loop {
//!     // Changes the device originates arrive on their own.
//!     for ev in dev.pump_collect(Duration::from_millis(200))? {
//!         if let Event::Property { path, prop, value } = ev {
//!             println!("{path:?} {prop} = {}", value.to_json());
//!         }
//!     }
//!     // Changes anyone else makes do not, so re-read for them.
//!     if last_read.elapsed() >= Duration::from_secs(2) {
//!         let fresh = dev.sync()?;
//!         if fresh != known {
//!             println!("changed underneath us");
//!             known = fresh;
//!         }
//!         last_read = Instant::now();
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

/// The hidraw transport. Off with `--no-default-features`, which is how the
/// crate is built for `wasm32-unknown-unknown`: everything below this module is
/// pure computation on bytes and trees, so the browser build keeps the codec,
/// the addressing, the DSP curves and VoxLab, and drops only the file I/O.
#[cfg(feature = "hidraw")]
pub mod hid;
pub mod vt;

/// The C ABI the single-file web GUI drives. No dependencies, no wasm-bindgen:
/// the page owns WebHID in JavaScript and hands byte slices across.
#[cfg(target_arch = "wasm32")]
pub mod wasm;

#[cfg(feature = "hidraw")]
use hid::Hid;
#[cfg(feature = "hidraw")]
use std::io;
#[cfg(feature = "hidraw")]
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

/// Payload bytes in one long report, either direction (report 3 OUT, 4 IN).
pub const REPORT_PAYLOAD: usize = 255;

/// Split one application message into report payloads.
///
/// `message = u32 LE length-of-body, then body`, then as many
/// [`REPORT_PAYLOAD`]-byte reports as that needs, the last zero padded. The
/// return value is always a whole number of reports, so a caller sends
/// `chunks(REPORT_PAYLOAD)` and nothing else. Report *ids* are the transport's
/// business and are not included — the hidraw transport prepends one byte, and
/// WebHID passes the id to `sendReport` separately.
pub fn frame_message(body: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
    framed.extend_from_slice(body);
    // `div_ceil` is 1.73; this crate supports 1.70.
    let reports = (framed.len() + REPORT_PAYLOAD - 1) / REPORT_PAYLOAD;
    framed.resize(reports * REPORT_PAYLOAD, 0);
    framed
}

/// Reassembles application messages from a stream of long IN report payloads.
///
/// Sans-io on purpose: this is the half of the transport that the browser build
/// needs and the half that has no business touching a file descriptor. There is
/// **no resynchronisation** and the protocol has no retransmit, so one lost
/// report of the ~241 in a full-state push means the message never completes —
/// [`take`] keeps returning `None` rather than inventing a tree.
///
/// [`take`]: Reassembler::take
#[derive(Debug, Default)]
pub struct Reassembler {
    buf: Vec<u8>,
}

impl Reassembler {
    /// `const` so a `thread_local!` can build one without a lazy init.
    pub const fn new() -> Self {
        Reassembler { buf: Vec::new() }
    }

    pub fn push(&mut self, payload: &[u8]) {
        self.buf.extend_from_slice(payload);
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Bytes held that have not yet formed a message — diagnostic only.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// The next complete message body, or `None` if one has not arrived.
    ///
    /// A message occupies a **whole number of reports**: the tail of its last
    /// one is zero padding and the next message begins at the following report
    /// boundary. So this consumes to that boundary rather than to the end of
    /// the body — which is also what makes two messages arriving back to back
    /// both come out. The earlier code kept the padding, then read it as a
    /// length of zero on the next call and cleared the whole buffer, throwing
    /// away any message that had arrived behind it.
    ///
    /// Callers must push whole report payloads, which keeps the buffer aligned.
    pub fn take(&mut self) -> Option<Vec<u8>> {
        // LOOP, so a dropped report does not strand what is queued behind it.
        // This used to `return None` after dropping padding, which contradicted
        // the comment below: a complete message already sitting after the
        // padding was not returned, and `Hid::recv` went back to waiting on the
        // endpoint for a report that had in fact already arrived. If it was the
        // last of a burst, recv timed out and `sync` reported "device did not
        // send its state tree" — the string this project treats as the wedge.
        loop {
            if self.buf.len() < 4 {
                return None;
            }
            let len = u32::from_le_bytes(self.buf[..4].try_into().unwrap()) as usize;
            // All-zero where a length should be is padding, or a report we are
            // not aligned to. Drop that ONE report and try again at the next
            // boundary, rather than discarding everything queued behind it.
            if len == 0 || len > 8 << 20 {
                let drop = REPORT_PAYLOAD.min(self.buf.len());
                self.buf.drain(..drop);
                continue;
            }
            if self.buf.len() < 4 + len {
                return None;
            }
            let msg = self.buf[4..4 + len].to_vec();
            let reports = (4 + len + REPORT_PAYLOAD - 1) / REPORT_PAYLOAD;
            let consumed = reports * REPORT_PAYLOAD;
            self.buf.drain(..consumed.min(self.buf.len()));
            return Some(msg);
        }
    }
}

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

#[cfg(feature = "hidraw")]
pub struct Streamer {
    pub hid: Hid,
    /// Last known full state, updated by [`Streamer::sync`].
    pub tree: Option<Node>,
}

#[cfg(feature = "hidraw")]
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
    ///
    /// Also the way to catch up with a change nobody told you about: the device
    /// pushes only what it does for itself, so this is what a monitor calls on a
    /// timer to see writes from the vendor app or another process. It replaces
    /// [`Streamer::tree`], and the returned [`Node`] compares with [`PartialEq`]
    /// against the one you were holding. Costs a HELLO and ~62 KB, about 180 ms.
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
    /// [`Streamer::tree`] already updated to match.
    ///
    /// *Device-originated* is the whole of it, and it is narrower than it
    /// sounds. A property written by another program — the vendor application,
    /// another process, another tab — produces no event here; the device
    /// notifies nobody of a host write. Pumping alone will therefore drift out
    /// of date, silently, and the cache will look authoritative while it does.
    /// Pair it with a periodic [`Streamer::sync`] if anything else can write.
    /// See the crate docs for a worked loop.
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
        /// Filter Q — dimensionless, so it prints bare.
        Q,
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
                Unit::Q => "",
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
        /// A measured table, interpolated. For a control whose law is neither a
        /// formula nor monotone in any tidy way — see [`EQ_Q`].
        Table(&'static [(f64, f64)]),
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
                Curve::Table(t) => interp(t, v),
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
                // The table is monotone, so run the interpolation backwards.
                Curve::Table(t) => {
                    if real <= t[0].1 {
                        return t[0].0;
                    }
                    if real >= t[t.len() - 1].1 {
                        return t[t.len() - 1].0;
                    }
                    let i = t.partition_point(|&(_, y)| y <= real).max(1);
                    let (x0, y0) = t[i - 1];
                    let (x1, y1) = t[i];
                    if (y1 - y0).abs() < f64::EPSILON {
                        x0
                    } else {
                        x0 + (real - y0) / (y1 - y0) * (x1 - x0)
                    }
                }
            }
        }
    }

    /// Linear interpolation over a `(position, value)` table, clamped at both
    /// ends. The table must be sorted by position.
    fn interp(t: &[(f64, f64)], v: f64) -> f64 {
        if v <= t[0].0 {
            return t[0].1;
        }
        if v >= t[t.len() - 1].0 {
            return t[t.len() - 1].1;
        }
        let i = t.partition_point(|&(x, _)| x <= v).max(1);
        let (x0, y0) = t[i - 1];
        let (x1, y1) = t[i];
        y0 + (v - x0) / (x1 - x0) * (y1 - y0)
    }

    /// The EQ Q controls' travel, measured on **all three bands**.
    ///
    /// MEASURED 2026-08-24 through the loopback rig: each band boosted to
    /// maximum in turn with the other two switched out, probed on a grid placed
    /// in octaves either side of that band's own centre, and Q read off the
    /// −3 dB bandwidth of the resulting peak.
    ///
    /// ```text
    /// travel    low     mid    high
    /// 0.00     1.11    1.03    1.08
    /// 0.25     2.38    1.83    2.50
    /// 0.50     6.33    5.25    6.74
    /// 0.75     9.91   10.89   13.43
    /// 1.00    18.03   20.66   20.48
    /// ```
    ///
    /// The three agree within the scatter of the method, so one table serves
    /// all of them. The values below are the mean.
    ///
    /// **The probe grid has to follow the centre frequency.** A fixed Hz grid
    /// cannot resolve a high-Q bell: at Q = 20 the −3 dB band is 50 Hz wide at
    /// 1 kHz and 225 Hz at 4.5 kHz. Sampling off-centre makes the peak look
    /// lower *and* the band look wider — it understates Q exactly where Q is
    /// highest. A first attempt on a fixed grid reported the law saturating
    /// near Q = 10; on a proper grid it keeps climbing to ~20.
    ///
    /// **`eqLowShelf` names the frequency, but the band measures as a BELL.**
    /// Its lift holds at ~12.7 dB and falls away on both sides of 200 Hz, which
    /// a shelf does not do. The peak height is flat across the whole Q travel
    /// on all three bands — they narrow, they do not shrink.
    pub const EQ_Q: &[(f64, f64)] = &[
        (0.00, 1.07),
        (0.25, 2.24),
        (0.50, 6.11),
        (0.75, 11.41),
        (1.00, 19.72),
    ];

    /// Every parameter whose real unit is known, with its curve.
    ///
    /// `eqLowQ`, `eqMidQ` and `eqHighQ` used to be absent here, because the
    /// vendor app has no UI for them and so offered no number to calibrate
    /// against. They are now present, calibrated against the hardware instead
    /// of against the app — see [`EQ_Q`].
    const CURVES: &[(&str, Curve, Unit)] = &[
        ("hpfFrequency", Curve::Quadratic(20.0, 180.0), Unit::Hz),
        // Transcribes what the vendor app PRINTS. MEASURED in audio, twice:
        // the filter actually rolls off at TWICE this — the app's 12 dB/Oct is
        // a 24 dB/octave filter. Kept as the app's number so a user comparing
        // the two sees the same thing; anything drawing or reasoning about the
        // filter must double it. It is also a four-position switch, and writing
        // between the positions snaps rather than interpolating (`docs/dsp.md`).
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
        // Measured, not derived from any app readout — the vendor app has no Q
        // control at all, so this is a number only a host can see. See `EQ_Q`.
        ("eqLowQ", Curve::Table(EQ_Q), Unit::Q),
        ("eqMidQ", Curve::Table(EQ_Q), Unit::Q),
        ("eqHighQ", Curve::Table(EQ_Q), Unit::Q),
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
            Unit::Q => format!("Q {real:.2}"),
            u => format!("{real:.2} {}", u.suffix()),
        })
    }

    /// Every channel-strip parameter's **factory value**, read out of a dump
    /// taken immediately after `SYSTEM.updateResetDeviceRequested`.
    ///
    /// This is what "default" means on this device — not a guess, and not the
    /// vendor app's idea of a preset, which it pushes over the top on connect.
    /// A UI's reset-to-default and a CLI's `--reset` should agree, so it lives
    /// here rather than in either of them.
    pub const FACTORY: &[(&str, f64)] = &[
        ("hpfFrequency", 0.527_046_263_217_926),
        ("hpfSlope", 0.333_333_343_267_440_8),
        ("deesserThreshold", 0.666_666_686_534_881_6),
        ("deesserFrequency", 0.755_928_933_620_452_9),
        ("deesserRatio", 0.471_404_522_657_394_4),
        ("deesserAttack", 0.422_549_009_323_120_1),
        ("deesserRelease", 0.389_029_949_903_488_16),
        ("deesserGain", 0.0),
        ("noiseGateThreshold", 0.25),
        ("noiseGateRange", 0.300_000_011_920_928_96),
        ("noiseGateAttack", 0.619_280_338_287_353_5),
        ("noiseGateHold", 0.0),
        ("noiseGateRelease", 0.375_803_679_227_829),
        ("noiseGateHysteresis", 0.200_000_002_980_232_24),
        ("compressorThreshold", 0.666_666_686_534_881_6),
        ("compressorRatio", 0.408_248_305_320_739_75),
        ("compressorAttack", 0.422_549_009_323_120_1),
        ("compressorRelease", 0.389_029_949_903_488_16),
        ("compressorGain", 0.222_222_223_877_906_8),
        ("eqLowGain", 0.5),
        ("eqLowQ", 0.020_202_022_045_850_754),
        ("eqLowShelf", 0.666_666_686_534_881_6),
        ("eqMidGain", 0.5),
        ("eqMidQ", 0.040_404_044_091_701_51),
        ("eqMidBell", 0.333_333_343_267_440_8),
        ("eqHighGain", 0.5),
        ("eqHighQ", 0.020_202_022_045_850_754),
        ("eqHighBell", 0.894_427_180_290_222_2),
        ("aphexAEMix", 0.550_000_011_920_929),
        ("aphexAETune", 0.811_844_170_093_536_4),
        ("aphexBBDrive", 0.550_000_011_920_929),
        ("aphexBBTune", 0.345_032_781_362_533_57),
        ("channelPan", 0.5),
    ];

    /// The factory value for one parameter, or `None` if it has none recorded.
    pub fn factory(prop: &str) -> Option<f64> {
        FACTORY.iter().find(|(p, _)| *p == prop).map(|&(_, v)| v)
    }

    /// Fields that live on the `CHANNEL` row, accept a write, read back
    /// perfectly — and do nothing to the audio.
    ///
    /// They are deliberately absent from [`CHAIN`], so neither the CLI's
    /// `advanced` listing nor a GUI built on it offers a control that cannot
    /// control anything. `streamerx set` and `streamerx dump` still reach them:
    /// this is a statement about what is worth *showing*, not a claim that the
    /// firmware lacks the field.
    ///
    /// Each entry is `(property, what was measured)`.
    pub const INERT: &[(&str, &str)] = &[
        (
            "hpfLowerOn",
            "all four combinations with hpfHigherOn, at BOTH 12 and 24 dB/oct, \
             ten probe tones: largest departure 0.65 dB while the filter itself \
             moved the same tones 96 dB in the same session",
        ),
        (
            "hpfHigherOn",
            "as hpfLowerOn — the pair was swept together and separately",
        ),
        (
            "channelPanL",
            "swept (0,1) (1,0) (0,0) (1,1) as ints and as doubles on CHANNEL{0} \
             and CHANNEL{4}: the L-R gap stayed inside 25.19..27.12 dB while \
             channelPan moved the same signal 260 dB in the same session",
        ),
        ("channelPanR", "as channelPanL — swept as a pair and singly"),
    ];

    /// The chain, grouped the way the vendor app's seven Advanced pages are.
    ///
    /// Parameters measured to do nothing are left out; see [`INERT`]. That also
    /// makes this an accurate picture of the app's pages, which never offered
    /// them either.
    ///
    /// The order is the app's paging order, which is also signal order apart
    /// from the exciter: high-pass, de-esser, gate, compressor, EQ, exciter,
    /// pan. Each group's first entry is its on/off switch — the black stompbox
    /// button in the pedal graphic, not the lamp under it.
    pub const CHAIN: &[(&str, &[&str])] = &[
        ("high-pass", &["hpfOn", "hpfFrequency", "hpfSlope"]),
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
        ("pan", &["channelPanOn", "channelPan"]),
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
/// The mixer fader's taper: stored position 0..1 -> dB.
///
/// MEASURED 2026-08-24 through the loopback rig, sweeping `MIX{70}` — the host's
/// own monitor cell — against a 997 Hz host tone and reading the capture with a
/// Hann-windowed FFT. 79-85 dB of range above the noise floor, median
/// repeatability 0.10 dB.
///
/// **Run twice at two different gains**, 10.8 dB apart, to rule out the top of
/// the sweep saturating: the two curves agree to within 0.28 dB at every point,
/// so the shape is the fader's and not the rig's.
///
/// The taper is not any tidy formula. Its middle is dB-linear at about −60 dB
/// per unit of position, it dives past −200 dB/unit below 0.2, and it has a
/// **flat spot straddling 0.667..0.750** — barely 0.3 dB across a span where the
/// neighbours move 2 dB — which reproduced in both runs. That plateau sits
/// exactly where every vendor profile parks its faders, so it reads as a
/// deliberate detent at the default rather than an artefact. A table is
/// therefore the honest representation; a curve fit would smooth away a real
/// feature of the hardware.
///
/// The numbers are **dB relative to the fader's own maximum**, not absolute
/// gain: nothing in this rig establishes an absolute 0 dB reference, so the
/// scale that can be stated honestly is "how far down from the top".
pub mod fader {
    /// `(position, dB below maximum)`, in position order.
    ///
    /// Four samples per point: two monitor-cell sweeps at levels 10.8 dB apart,
    /// averaged, with a stream-send sweep agreeing to a median of 0.07 dB.
    pub const TAPER: &[(f64, f64)] = &[
        (0.042, -60.92),
        (0.083, -55.86),
        (0.125, -47.97),
        (0.167, -37.88),
        (0.208, -29.43),
        (0.250, -26.90),
        (0.292, -24.42),
        (0.333, -21.92),
        (0.375, -19.46),
        (0.417, -16.94),
        (0.458, -14.47),
        (0.500, -11.91),
        (0.542, -10.76),
        (0.583, -9.46),
        (0.625, -7.72),
        (0.667, -5.90),
        (0.700, -5.97),
        (0.708, -5.99),
        (0.710, -5.97),
        (0.750, -5.64),
        (0.792, -4.69),
        (0.833, -4.03),
        (0.875, -3.34),
        (0.917, -2.55),
        (0.958, -1.26),
        (1.000, 0.00),
    ];

    /// Where the vendor app parks every profile, and the factory's own value.
    pub const DEFAULT_POSITION: f64 = 0.71;

    /// dB below maximum for a fader position, linearly interpolated between
    /// measured points.
    ///
    /// Returns `None` at or below the lowest measured position: the sweep's
    /// bottom point sits 61 dB down and the next one is the noise floor, so
    /// anything below that is not a measurement and should be shown as off
    /// rather than as a number.
    ///
    /// ```
    /// use streamerx::fader;
    /// assert_eq!(fader::db(1.0), Some(0.0));
    /// let at_default = fader::db(0.71).unwrap();
    /// assert!((at_default - -5.97).abs() < 0.01);
    /// assert!(fader::db(0.0).is_none());
    /// ```
    pub fn db(position: f64) -> Option<f64> {
        if !position.is_finite() {
            return None;
        }
        let first = TAPER[0];
        if position < first.0 {
            return None;
        }
        if position >= 1.0 {
            return Some(0.0);
        }
        let i = TAPER.partition_point(|&(p, _)| p <= position);
        if i == 0 {
            return Some(first.1);
        }
        if i >= TAPER.len() {
            return Some(TAPER[TAPER.len() - 1].1);
        }
        let (p0, d0) = TAPER[i - 1];
        let (p1, d1) = TAPER[i];
        let t = if (p1 - p0).abs() < f64::EPSILON {
            0.0
        } else {
            (position - p0) / (p1 - p0)
        };
        Some(d0 + t * (d1 - d0))
    }

    /// `"-5.97 dB"`, or `"off"` below the measured range.
    pub fn show(position: f64) -> String {
        match db(position) {
            Some(v) if v > -0.005 => "0.0 dB".to_string(),
            Some(v) => format!("{v:.1} dB"),
            None => "off".to_string(),
        }
    }
}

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
        0 => "Mic/Instrument",
        1 => "Headset",
        2 => "Wireless Mic",
        // Named for what it IS rather than which socket it is. USB 1 carries
        // the host's own playback back into the mixer, which is the hardware
        // loopback this project exists partly to switch off — calling it
        // "USB 1" tells a user nothing about why it matters.
        7 => "USB (loopback)",
        8 => "HDMI",
        9 => "USB Mic",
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
mod framing_tests {
    use super::*;

    #[test]
    fn frame_message_pads_to_whole_reports() {
        // 4 length bytes + 4 body = 8, one report.
        let one = frame_message(&HELLO);
        assert_eq!(one.len(), REPORT_PAYLOAD);
        assert_eq!(&one[..4], &4u32.to_le_bytes());
        assert_eq!(&one[4..8], &HELLO);
        assert!(
            one[8..].iter().all(|&b| b == 0),
            "tail must be zero padding"
        );

        // 4 + 252 = 256, which needs two reports, not one.
        let two = frame_message(&[0xab; 252]);
        assert_eq!(two.len(), 2 * REPORT_PAYLOAD);
    }

    #[test]
    fn reassembler_round_trips_a_multi_report_message() {
        // A full state push is ~241 reports; nothing about this is special
        // except that it must not be assembled from a single one.
        let body: Vec<u8> = (0..60_000u32).map(|i| (i % 251) as u8).collect();
        let wire = frame_message(&body);
        let mut rx = Reassembler::new();
        for (n, chunk) in wire.chunks(REPORT_PAYLOAD).enumerate() {
            rx.push(chunk);
            if n + 1 < wire.len() / REPORT_PAYLOAD {
                assert!(rx.take().is_none(), "completed early at report {n}");
            }
        }
        assert_eq!(rx.take().unwrap(), body);
        assert_eq!(rx.pending(), 0, "padding must not be left behind");
    }

    /// The protocol has no retransmit and no resynchronisation, so a lost
    /// report means the message never completes. It must NOT invent one.
    #[test]
    fn a_lost_report_yields_nothing_rather_than_a_short_message() {
        let body: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let wire = frame_message(&body);
        let mut rx = Reassembler::new();
        for (n, chunk) in wire.chunks(REPORT_PAYLOAD).enumerate() {
            if n == 2 {
                continue; // drop one in the middle
            }
            rx.push(chunk);
        }
        assert!(rx.take().is_none(), "a truncated message must not decode");
    }

    #[test]
    fn zero_padding_alone_is_not_a_message() {
        let mut rx = Reassembler::new();
        rx.push(&[0u8; REPORT_PAYLOAD]);
        assert!(rx.take().is_none());
        assert_eq!(rx.pending(), 0, "padding is discarded, not accumulated");
    }

    #[test]
    fn back_to_back_messages_both_come_out() {
        let mut wire = frame_message(&[1, 2, 3]);
        wire.extend_from_slice(&frame_message(&[4, 5]));
        let mut rx = Reassembler::new();
        rx.push(&wire);
        assert_eq!(rx.take().unwrap(), vec![1, 2, 3]);
        assert_eq!(rx.take().unwrap(), vec![4, 5]);
        assert!(rx.take().is_none());
    }

    /// Padding must not strand what is queued behind it.
    ///
    /// `take()` dropped the padding report and returned `None`, so a complete
    /// message already sitting after it was not handed over. `Hid::recv` then
    /// waited on the endpoint for a report that had already arrived, and if it
    /// was the last of a burst the read timed out and `sync` reported "device
    /// did not send its state tree" — the string this project treats as the
    /// panel wedge. One call must return the message.
    #[test]
    fn a_message_behind_padding_is_not_stranded() {
        let mut wire = vec![0u8; REPORT_PAYLOAD];
        wire.extend_from_slice(&frame_message(&[7, 8, 9]));
        let mut rx = Reassembler::new();
        rx.push(&wire);
        assert_eq!(rx.take().unwrap(), vec![7, 8, 9]);
        assert!(rx.take().is_none());
    }
}

#[cfg(test)]
mod inert_tests {
    use super::dsp;

    /// A control that cannot control anything must not be offered as one.
    #[test]
    fn nothing_measured_inert_appears_in_the_chain() {
        for (prop, why) in dsp::INERT {
            assert!(!why.is_empty(), "{prop} must record what was measured");
            for (group, params) in dsp::CHAIN {
                assert!(
                    !params.contains(prop),
                    "{prop} is measured inert but still listed under {group}"
                );
            }
        }
    }

    /// The switch is always the group's first entry — the UI and the CLI both
    /// rely on it, and pruning the lists is exactly when that could break.
    #[test]
    fn every_group_still_leads_with_its_switch() {
        for (group, params) in dsp::CHAIN {
            let first = params.first().expect("a group with no parameters");
            assert!(
                first.ends_with("On"),
                "{group} leads with {first}, which is not a switch"
            );
        }
    }
}

#[cfg(test)]
mod fader_tests {
    use super::fader;

    #[test]
    fn the_measured_table_is_ordered_and_anchored() {
        let t = fader::TAPER;
        assert!(
            t.windows(2).all(|w| w[0].0 < w[1].0),
            "positions must ascend"
        );
        assert_eq!(t[t.len() - 1], (1.0, 0.0), "the top is the 0 dB reference");
        assert!(
            t.iter().all(|&(_, db)| db <= 0.0),
            "nothing is above maximum"
        );
    }

    #[test]
    fn interpolates_between_measured_points_and_refuses_below_them() {
        assert_eq!(fader::db(1.0), Some(0.0));
        assert_eq!(fader::db(2.0), Some(0.0), "clamped, not extrapolated");
        // Halfway between the 0.500 and 0.542 rows.
        let mid = fader::db(0.521).unwrap();
        assert!(mid < -10.7 && mid > -11.92, "got {mid}");
        // Below the lowest measured point there is no honest number.
        assert!(fader::db(0.0).is_none());
        assert!(fader::db(0.01).is_none());
        assert!(fader::db(f64::NAN).is_none());
    }

    /// The number the GUI puts on its reference mark. MEASURED three times —
    /// two monitor sweeps 10.8 dB apart and one stream-send sweep.
    #[test]
    fn the_vendor_default_sits_six_db_down() {
        let d = fader::db(fader::DEFAULT_POSITION).unwrap();
        assert!((d - -5.97).abs() < 0.02, "0.71 measured at {d} dB");
        assert_eq!(fader::show(fader::DEFAULT_POSITION), "-6.0 dB");
        assert_eq!(fader::show(1.0), "0.0 dB");
        assert_eq!(fader::show(0.0), "off");
    }

    /// The flat spot straddling 0.667..0.750 reproduced in all three sweeps and
    /// is a real feature of the hardware, not noise. A curve fit would smooth it
    /// away; this pins that the table has not been "tidied up".
    #[test]
    fn the_detent_at_the_default_survives() {
        let a = fader::db(0.667).unwrap();
        let b = fader::db(0.750).unwrap();
        assert!((a - b).abs() < 0.5, "the plateau flattened: {a} vs {b}");
        let below = fader::db(0.625).unwrap();
        assert!(below < a - 1.0, "0.625 should be well below the plateau");
    }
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
        assert_eq!(s[4].label(), "USB (loopback)");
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
        // The Q controls WERE uncalibrated — the vendor app has no Q knob, so
        // there was no displayed number to fit. They are now measured directly
        // off the -3 dB bandwidth of a boosted mid bell, so they have a unit.
        let (q, unit) = dsp::to_unit("eqMidQ", 0.5).expect("Q is measured now");
        assert_eq!(unit, dsp::Unit::Q);
        assert!((q - 6.11).abs() < 0.01, "measured Q at half travel: {q}");
        assert!(
            dsp::to_unit("eqLowQ", 0.0).unwrap().0 < 1.5,
            "widest at zero"
        );
        assert!(
            dsp::to_unit("eqHighQ", 1.0).unwrap().0 > 19.0,
            "narrowest at full"
        );
        assert_eq!(dsp::show("eqMidQ", 0.25).as_deref(), Some("Q 2.24"));
        // Interpolated between measured points, and clamped outside them.
        let mid = dsp::to_unit("eqMidQ", 0.375).unwrap().0;
        assert!(mid > 2.24 && mid < 6.11, "interpolates: {mid}");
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
