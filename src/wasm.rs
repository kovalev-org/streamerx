//! The C ABI the single-file web GUI drives.
//!
//! Deliberately **not** `wasm-bindgen`. The crate has no dependencies and this
//! module keeps it that way: the page owns `navigator.hid` in JavaScript —
//! `requestDevice`, `open`, `sendReport`, the `inputreport` event — and hands
//! raw byte slices across a handful of `extern "C"` functions. That split is
//! also the one the ecosystem converged on independently (RMK's `rynk-wasm`
//! does the same), and it dodges `web-sys`'s WebHID bindings, whose WebIDL has
//! not been touched since 2021 and reaches neither `HIDDevice.forget()` nor
//! worker scope.
//!
//! # Calling convention
//!
//! Values come back through one module-owned buffer, never through returned
//! pointers: call a function, then read `sx_out_ptr()`/`sx_out_len()` before
//! calling anything else. Functions that can fail return `0` for success and a
//! negative number otherwise, leaving a UTF-8 message in the same buffer.
//!
//! ```js
//! const ok = wasm.sx_frame_set_stream(4, 0.0);
//! const out = new Uint8Array(mem.buffer, wasm.sx_out_ptr(), wasm.sx_out_len());
//! if (ok < 0) throw new Error(new TextDecoder().decode(out));
//! for (let i = 0; i < out.length; i += 255) await dev.sendReport(3, out.slice(i, i + 255));
//! ```
//!
//! Byte buffers going the other way are allocated with [`sx_alloc`] and must be
//! released with [`sx_free`].

use crate::vt::{json_str, Node, Value};
use crate::{dsp, voxlab};
use std::cell::RefCell;

/// Report id the device's long OUT report carries. The GUI passes this to
/// `sendReport`; the frames this module builds do not include it.
pub const REPORT_ID_OUT: u8 = 3;
/// Report id of the long IN report, for the page's `inputreport` filter.
pub const REPORT_ID_IN: u8 = 4;

struct State {
    rx: crate::Reassembler,
    tree: Option<Node>,
    out: Vec<u8>,
    /// Bumped every time a complete state tree lands. A caller waits for this
    /// to change rather than for `tree` to become `Some`, so it can keep
    /// serving the old tree while the new one is still arriving — a full push
    /// is ~241 reports and takes ~190 ms, and throwing the cache away up front
    /// makes every write in that window fail.
    generation: u32,
}

impl State {
    const fn new() -> State {
        State {
            rx: crate::Reassembler::new(),
            tree: None,
            out: Vec::new(),
            generation: 0,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::new()) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Put a UTF-8 message in the output buffer and report failure.
fn fail(s: impl AsRef<str>) -> i32 {
    with(|st| {
        st.out.clear();
        st.out.extend_from_slice(s.as_ref().as_bytes());
    });
    -1
}

fn put_out(bytes: &[u8]) {
    with(|st| {
        st.out.clear();
        st.out.extend_from_slice(bytes);
    });
}

// --------------------------------------------------------------- memory

/// Allocate `n` bytes for the caller to write into. Release with [`sx_free`].
///
/// # Safety
/// The returned pointer is valid for `n` bytes until passed to [`sx_free`].
#[no_mangle]
pub extern "C" fn sx_alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Release a buffer from [`sx_alloc`].
///
/// # Safety
/// `p` must have come from [`sx_alloc`] with the same `n`, and not been freed.
#[no_mangle]
pub unsafe extern "C" fn sx_free(p: *mut u8, n: usize) {
    if !p.is_null() {
        drop(Vec::from_raw_parts(p, 0, n));
    }
}

/// Start of the module-owned output buffer. Valid until the next ABI call.
#[no_mangle]
pub extern "C" fn sx_out_ptr() -> *const u8 {
    with(|st| st.out.as_ptr())
}

/// Length of the output buffer.
#[no_mangle]
pub extern "C" fn sx_out_len() -> usize {
    with(|st| st.out.len())
}

/// # Safety
/// `p`/`n` must describe an initialised, readable byte range.
unsafe fn slice<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, n)
    }
}

/// # Safety
/// As [`slice`], and the bytes must be valid UTF-8.
unsafe fn text<'a>(p: *const u8, n: usize) -> &'a str {
    std::str::from_utf8(slice(p, n)).unwrap_or("")
}

// --------------------------------------------------------------- receive

// There is no `sx_reset` that also drops the cached tree. One existed, unused,
// and its doc told you to call it before a fresh HELLO — while `sx_rx_clear`,
// the one the page actually calls, says the same of itself. Two exports
// claiming the same job is how a caller ends up wiping the tree it is about to
// need: the cache must survive until its replacement has landed.

/// Feed one long IN report payload (255 bytes, report id 4, **without** the id).
///
/// Returns a bitmask of what completed: `1` a full state tree, `2` one or more
/// property pushes, `4` a subtree insert. `0` means the message is still
/// arriving — a full state push is ~241 reports.
///
/// # Safety
/// `p`/`n` must describe a readable byte range.
#[no_mangle]
pub unsafe extern "C" fn sx_rx_push(p: *const u8, n: usize) -> i32 {
    let payload = slice(p, n);
    with(|st| {
        st.rx.push(payload);
        let mut got = 0;
        while let Some(body) = st.rx.take() {
            match crate::decode_message(&body) {
                crate::Event::FullState(node) => {
                    st.tree = Some(node);
                    st.generation = st.generation.wrapping_add(1);
                    got |= 1;
                }
                ev => {
                    // Fold pushes into the cached tree exactly as the native
                    // session does. A push that does not resolve means the
                    // cache has drifted, and a drifted tree is worse than none
                    // — it looks like a healthy answer — so drop it and let the
                    // page re-sync.
                    let applied = match &ev {
                        crate::Event::Property { path, prop, value } => st
                            .tree
                            .as_mut()
                            .map(|t| t.set_prop(path, prop, value.clone())),
                        crate::Event::AddChild {
                            parent,
                            index,
                            node,
                        } => st
                            .tree
                            .as_mut()
                            .map(|t| t.add_child(parent, *index, node.clone())),
                        // No FullState arm: the outer match already took it.
                        crate::Event::Unknown { .. } => Some(true),
                        _ => Some(true),
                    };
                    if applied == Some(false) {
                        st.tree = None;
                    }
                    got |= match ev {
                        crate::Event::AddChild { .. } => 4,
                        _ => 2,
                    };
                }
            }
        }
        got
    })
}

/// Drop a half-arrived message without touching the cached tree.
///
/// This is what to call before re-sending HELLO: the old tree stays readable
/// and writable until the new one has fully landed.
#[no_mangle]
pub extern "C" fn sx_rx_clear() {
    with(|st| st.rx.clear());
}

/// How many complete state trees have landed. Wait for this to change.
#[no_mangle]
pub extern "C" fn sx_tree_gen() -> u32 {
    with(|st| st.generation)
}

/// dB below maximum for a fader position, off the measured taper.
///
/// Returns a large negative sentinel below the measured range rather than an
/// invented number — see [`crate::fader::db`].
#[no_mangle]
pub extern "C" fn sx_fader_db(position: f64) -> f64 {
    crate::fader::db(position).unwrap_or(-1000.0)
}

/// One DSP parameter's value in its real unit, for a control that has to keep
/// formatting while it is being dragged.
///
/// Returns NaN for a property with no calibrated curve. The three EQ Q controls
/// used to be the example here; they are calibrated now (`dsp::EQ_Q`) and the
/// page reads its Q range straight off this export, so do not reinstate that
/// claim without checking `dsp::CURVES`.
///
/// # Safety
/// `prop`/`prop_len` must describe readable UTF-8.
#[no_mangle]
pub unsafe extern "C" fn sx_dsp_real(prop: *const u8, prop_len: usize, v: f64) -> f64 {
    let prop = text(prop, prop_len);
    dsp::to_unit(prop, v).map(|(r, _)| r).unwrap_or(f64::NAN)
}

/// The same value formatted the way the vendor app shows it — `"70.00 Hz"` —
/// written to the output buffer. Empty for an uncalibrated property.
///
/// # Safety
/// `prop`/`prop_len` must describe readable UTF-8.
#[no_mangle]
pub unsafe extern "C" fn sx_dsp_show(prop: *const u8, prop_len: usize, v: f64) -> i32 {
    let prop = text(prop, prop_len).to_string();
    let out = dsp::show(&prop, v).unwrap_or_default();
    put_out(out.as_bytes());
    0
}

/// Where the vendor app parks every profile: the reference mark's position.
#[no_mangle]
pub extern "C" fn sx_fader_default() -> f64 {
    crate::fader::DEFAULT_POSITION
}

// --------------------------------------------------------------- transmit

fn emit(bodies: &[Vec<u8>]) -> i32 {
    let mut out = Vec::new();
    for b in bodies {
        out.extend_from_slice(&crate::frame_message(b));
    }
    put_out(&out);
    0
}

/// Framed HELLO, ready to send as `sendReport(3, …)`.
#[no_mangle]
pub extern "C" fn sx_frame_hello() -> i32 {
    emit(&[crate::HELLO.to_vec()])
}

/// One property write: where, what, and the value.
type Write = (Vec<usize>, String, Value);

fn set_body(path: &[usize], prop: &str, v: Value) -> Write {
    (path.to_vec(), prop.to_string(), v)
}

/// Resolve against the cached tree, build the writes, **apply them to the cache**
/// and frame them.
///
/// Applying locally is what makes a UI possible on a protocol with no
/// acknowledgement. The device never echoes a host write, so a cache that only
/// learns from device pushes drifts the instant anything is set from here; the
/// alternative — re-reading the whole 62 KB tree after every fader move — costs
/// ~190 ms and, worse, leaves a window with no tree at all. We know exactly what
/// we wrote, so we record it. Anything the device disagrees with comes back as a
/// push and overwrites this, and a physical knob turn does the same.
fn build(f: impl FnOnce(&Node) -> Result<Vec<Write>, String>) -> i32 {
    let writes = with(|st| match st.tree.as_ref() {
        None => Err("no state tree yet — send HELLO first".to_string()),
        Some(t) => f(t),
    });
    match writes {
        Ok(ws) => {
            with(|st| {
                if let Some(t) = st.tree.as_mut() {
                    for (path, prop, v) in &ws {
                        t.set_prop(path, prop, v.clone());
                    }
                }
            });
            let bodies: Vec<Vec<u8>> = ws
                .iter()
                .map(|(path, prop, v)| crate::encode_property(path, prop, v))
                .collect();
            emit(&bodies)
        }
        Err(e) => fail(e),
    }
}

fn channel_row(tree: &Node, input_id: i32) -> Result<usize, String> {
    let rows = tree.table(crate::TYPE_CHANNEL);
    for (n, &raw) in rows.iter().enumerate() {
        if crate::channel_input(tree, n) == Some(input_id) {
            return Ok(raw);
        }
    }
    Err(format!(
        "no CHANNEL row with channelInputSource = {input_id}"
    ))
}

fn inputsource_row(tree: &Node, input_id: i32) -> Result<usize, String> {
    tree.table("INPUTSOURCE")
        .into_iter()
        .find(|&i| tree.child(&[i]).and_then(|n| n.get("inputId")) == Some(&Value::Int(input_id)))
        .ok_or_else(|| format!("no INPUTSOURCE row with inputId = {input_id}"))
}

/// `STREAMERXSTREAMMIX{channel}.streammixmixLevel` — a strip's send to the
/// stream. Channel 4 (USB 1) is the hardware loopback; zero it to kill it.
#[no_mangle]
pub extern "C" fn sx_frame_set_stream(channel: usize, level: f64) -> i32 {
    if !(0.0..=1.0).contains(&level) {
        return fail("stream level must be 0.0..1.0");
    }
    build(|t| {
        let path = crate::stream_path(t, channel).map_err(|e| e.to_string())?;
        Ok(vec![set_body(
            &path,
            crate::PROP_STREAM_LEVEL,
            Value::Double(level),
        )])
    })
}

/// `MIX{inputId*10}.mixLevelWithAnchor` — a strip's monitor fader.
///
/// **Refuses on a linked row.** With `mixLink` true the firmware ignores the
/// whole cell while the write still reads back correctly, which is the single
/// most expensive false confirmation in this protocol.
#[no_mangle]
pub extern "C" fn sx_frame_set_monitor(input_id: i32, position: f64) -> i32 {
    if !(0.0..=1.0).contains(&position) {
        return fail("monitor position must be 0.0..1.0");
    }
    build(|t| {
        let path = crate::monitor_path(t, input_id).map_err(|e| e.to_string())?;
        let node = t.child(&path).ok_or("monitor row vanished")?;
        if node.get("mixLink") == Some(&Value::Bool(true)) {
            return Err(format!(
                "input {input_id} is linked — the device ignores the whole MIX \
                 cell while mixLink is true. Unlink it first."
            ));
        }
        let v = crate::monitor_level(&format!("{position}"));
        Ok(vec![set_body(&path, crate::PROP_MONITOR_LEVEL, v)])
    })
}

/// `MIX{inputId*10}.mixLink` — the gate in front of the monitor fader.
#[no_mangle]
pub extern "C" fn sx_frame_set_link(input_id: i32, on: i32) -> i32 {
    build(|t| {
        let path = crate::monitor_path(t, input_id).map_err(|e| e.to_string())?;
        Ok(vec![set_body(&path, "mixLink", Value::Bool(on != 0))])
    })
}

/// `MIX{inputId*10}.mixMute`. Linked rows are refused for the same reason as
/// the fader: the firmware ignores the cell.
#[no_mangle]
pub extern "C" fn sx_frame_set_mute(input_id: i32, on: i32) -> i32 {
    build(|t| {
        let path = crate::monitor_path(t, input_id).map_err(|e| e.to_string())?;
        let node = t.child(&path).ok_or("monitor row vanished")?;
        if node.get("mixLink") == Some(&Value::Bool(true)) {
            return Err(format!("input {input_id} is linked — unlink before muting"));
        }
        Ok(vec![set_body(&path, "mixMute", Value::Bool(on != 0))])
    })
}

/// A boolean on the `CHANNEL` row wired to `input_id` — an effect's on/off
/// switch, `channelAdvancedProcessing`, `channelBypassProcessing`.
///
/// # Safety
/// `prop`/`prop_len` must describe readable UTF-8.
#[no_mangle]
pub unsafe extern "C" fn sx_frame_set_channel_bool(
    input_id: i32,
    prop: *const u8,
    prop_len: usize,
    on: i32,
) -> i32 {
    let prop = text(prop, prop_len).to_string();
    if prop.is_empty() {
        return fail("empty property name");
    }
    build(|t| {
        let raw = channel_row(t, input_id)?;
        Ok(vec![set_body(&[raw], &prop, Value::Bool(on != 0))])
    })
}

/// A normalised 0..1 parameter on the `CHANNEL` row wired to `input_id`.
///
/// The device stores every DSP parameter as 0..1 and clamps nothing, so the
/// range check here is the only thing between a caller's typo and a silently
/// nonsensical channel.
///
/// # Safety
/// `prop`/`prop_len` must describe readable UTF-8.
#[no_mangle]
pub unsafe extern "C" fn sx_frame_set_channel_double(
    input_id: i32,
    prop: *const u8,
    prop_len: usize,
    v: f64,
) -> i32 {
    let prop = text(prop, prop_len).to_string();
    if prop.is_empty() {
        return fail("empty property name");
    }
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return fail(format!("{prop} must be 0.0..1.0, got {v}"));
    }
    build(|t| {
        let raw = channel_row(t, input_id)?;
        Ok(vec![set_body(&[raw], &prop, Value::Double(v))])
    })
}

/// Preamp gain in whole dB on `INPUTSOURCE{inputId}`.
///
/// Which field the panel's Level control edits depends on the mode, so this
/// reads `inputMicrophoneType` and writes the matching one rather than assuming.
#[no_mangle]
pub extern "C" fn sx_frame_set_gain(input_id: i32, db: i32) -> i32 {
    let Some(db) = crate::gain_db(db) else {
        return fail(format!(
            "gain must be {}..={} dB",
            crate::GAIN_MIN_DB,
            crate::GAIN_MAX_DB
        ));
    };
    build(|t| {
        let raw = inputsource_row(t, input_id)?;
        let node = t.child(&[raw]).ok_or("INPUTSOURCE row vanished")?;
        let instrument = matches!(node.get("inputMicrophoneType"), Some(Value::Int(1)));
        let prop = if instrument {
            "inputInstrumentGain"
        } else {
            "inputMicrophoneGain"
        };
        Ok(vec![set_body(&[raw], prop, Value::Int(db))])
    })
}

/// Apply one of the four mix profiles by name.
///
/// The device does **not** apply `activeStreamerXMixPreset` itself — the vendor
/// app writes the individual levels, so this writes them too, then the field
/// last so a reader sees a consistent state.
///
/// # Safety
/// `name`/`name_len` must describe readable UTF-8.
#[no_mangle]
pub unsafe extern "C" fn sx_frame_profile(name: *const u8, name_len: usize) -> i32 {
    let want = text(name, name_len).to_string();
    let Some(&(_, id, strips)) = crate::PROFILES.iter().find(|(n, ..)| *n == want) else {
        let names: Vec<&str> = crate::PROFILES.iter().map(|(n, ..)| *n).collect();
        return fail(format!(
            "unknown profile {want:?} — try {}",
            names.join(", ")
        ));
    };
    build(|t| {
        let mut bodies = Vec::new();
        for s in strips {
            let mix = crate::monitor_path(t, s.input_id).map_err(|e| e.to_string())?;
            bodies.push(set_body(&mix, "mixLink", Value::Bool(s.link)));
            bodies.push(set_body(
                &mix,
                crate::PROP_MONITOR_LEVEL,
                Value::Str(s.monitor.to_string()),
            ));
            // The stream send hangs off the CHANNEL row, not the MIX row.
            let channel = (0..t.table(crate::TYPE_CHANNEL).len())
                .find(|&c| crate::channel_input(t, c) == Some(s.input_id))
                .ok_or_else(|| format!("no CHANNEL row for input {}", s.input_id))?;
            let stream = crate::stream_path(t, channel).map_err(|e| e.to_string())?;
            bodies.push(set_body(
                &stream,
                crate::PROP_STREAM_LEVEL,
                Value::Double(s.stream),
            ));
        }
        let audio = t
            .table(crate::TYPE_AUDIO)
            .first()
            .copied()
            .ok_or("no AUDIO node")?;
        bodies.push(set_body(
            &[audio],
            "activeStreamerXMixPreset",
            Value::Int(id),
        ));
        Ok(bodies)
    })
}

/// `INPUTSOURCE{n}.inputPower` — P48 phantom power on the combo jack.
///
/// Two things the caller should have said out loud first: 48 V down the XLR
/// pins is safe for condenser mics but can damage some ribbon mics and
/// unbalanced sources, and RØDE mute the combo jack for ~3 s while it comes up,
/// so anything measured inside that window reads as a dead input.
#[no_mangle]
pub extern "C" fn sx_frame_set_phantom(input_id: i32, on: i32) -> i32 {
    build(|t| {
        let raw = inputsource_row(t, input_id)?;
        Ok(vec![set_body(
            &[raw],
            "inputPower",
            Value::Int(i32::from(on != 0)),
        )])
    })
}

/// `INPUTSOURCE{n}.inputMicrophoneType` — instrument level (`1`) or mic (`3`).
///
/// Two measured behaviours are baked in here, and both are why this is not one
/// write:
///
/// * **Writing the value the field already holds is a no-op**, and after a power
///   cycle the tree keeps its pre-boot value while the hardware has booted to
///   mic — so a naive write reports success and moves nothing. This drives
///   through the other state when the tree already agrees. The encoder ring is
///   the only real witness: PINK is mic, BLUE is instrument.
/// * **A mode change bypasses the channel's whole effects chain** (isolated by a
///   tree diff either side of one toggle: `channelBypassProcessing` false ->
///   true was the only other property that moved). This restores whatever the
///   caller had, so flipping the switch does not silently kill their processing.
///
/// The device also restores its own remembered gain for the new mode, which is
/// left alone deliberately — that is the hardware's preference, not a bug.
#[no_mangle]
pub extern "C" fn sx_frame_set_instrument(input_id: i32, on: i32) -> i32 {
    let want = if on != 0 { 1 } else { 3 };
    build(|t| {
        let raw = inputsource_row(t, input_id)?;
        let node = t
            .child(&[raw])
            .ok_or_else(|| "INPUTSOURCE row vanished".to_string())?;
        let mut bodies = Vec::new();
        if node.get("inputMicrophoneType") == Some(&Value::Int(want)) {
            bodies.push(set_body(
                &[raw],
                "inputMicrophoneType",
                Value::Int(if want == 1 { 3 } else { 1 }),
            ));
        }
        bodies.push(set_body(&[raw], "inputMicrophoneType", Value::Int(want)));
        if let Ok(ch) = channel_row(t, input_id) {
            if let Some(prev) = t
                .child(&[ch])
                .and_then(|n| boolean(n.get("channelBypassProcessing")))
            {
                bodies.push(set_body(
                    &[ch],
                    "channelBypassProcessing",
                    Value::Bool(prev),
                ));
            }
        }
        Ok(bodies)
    })
}

fn singleton(tree: &Node, ty: &str) -> Result<usize, String> {
    tree.table(ty)
        .first()
        .copied()
        .ok_or_else(|| format!("no {ty} node"))
}

/// `SYSTEM.systemChannelSelected` — which of the three sources the device is
/// actually reading: `0` mic, `1` headset, `2` wireless.
///
/// Only one is live at a time. At `2` the combo jack is not read at all and
/// every mic measurement returns exact digital zero on healthy hardware, which
/// is why this is worth showing in a UI rather than leaving implicit.
#[no_mangle]
pub extern "C" fn sx_frame_set_selected_channel(which: i32) -> i32 {
    if !(0..=2).contains(&which) {
        return fail("selected channel must be 0 (mic), 1 (headset) or 2 (wireless)");
    }
    build(|t| {
        let raw = singleton(t, crate::TYPE_SYSTEM)?;
        Ok(vec![set_body(
            &[raw],
            "systemChannelSelected",
            Value::Int(which),
        )])
    })
}

/// Button-LED brightness, lit and unlit, on the `GUI` node.
///
/// The device stores anything it is given without complaint, so the range check
/// here is the only thing that makes a read-back meaningful.
#[no_mangle]
pub extern "C" fn sx_frame_set_brightness(active: i32, inactive: i32) -> i32 {
    for (what, v) in [("active", active), ("inactive", inactive)] {
        if !(0..=crate::BRIGHTNESS_MAX).contains(&v) {
            return fail(format!(
                "{what} brightness {v} is outside 0..{}",
                crate::BRIGHTNESS_MAX
            ));
        }
    }
    build(|t| {
        let raw = singleton(t, crate::TYPE_GUI)?;
        Ok(vec![
            set_body(&[raw], crate::PROP_ACTIVE_BRIGHTNESS, Value::Int(active)),
            set_body(
                &[raw],
                crate::PROP_INACTIVE_BRIGHTNESS,
                Value::Int(inactive),
            ),
        ])
    })
}

/// `SYSTEM.updateResetDeviceRequested` — a **real factory reset**.
///
/// One boolean, exactly as the vendor app writes it. The device then reboots
/// without replying, leaves the bus for ~15 s and comes back on a new address
/// with a new `/dev/hidraw` node. It wipes the mic DSP, the preamp mode and
/// gain, the stream sends and the button brightness, and keeps the serial
/// number, the firmware and the SMART-pad audio. The caller is responsible for
/// asking the human first and for saving a dump.
#[no_mangle]
pub extern "C" fn sx_frame_reset_device() -> i32 {
    build(|t| {
        let raw = singleton(t, crate::TYPE_SYSTEM)?;
        Ok(vec![set_body(
            &[raw],
            crate::PROP_RESET_DEVICE,
            Value::Bool(true),
        )])
    })
}

// --------------------------------------------------------------- model

fn v_json(v: Option<&Value>) -> String {
    match v {
        Some(v) => v.to_json(),
        None => "null".to_string(),
    }
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Double(d)) => Some(*d),
        Some(Value::Int(i)) => Some(*i as f64),
        _ => None,
    }
}

fn boolean(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

/// The whole GUI model as JSON, written to the output buffer.
///
/// Everything the page renders is computed here rather than in JavaScript, so
/// the DSP curves, the VoxLab expansion and the row addressing have exactly one
/// implementation — the one with the tests and the measurements behind it.
#[no_mangle]
pub extern "C" fn sx_model_json() -> i32 {
    let json = with(|st| {
        let Some(t) = st.tree.as_ref() else {
            return Err("no state tree yet".to_string());
        };
        Ok(model(t))
    });
    match json {
        Ok(s) => {
            put_out(s.as_bytes());
            0
        }
        Err(e) => fail(e),
    }
}

/// The raw tree, for a "dump" button. Large — ~150 KB of JSON.
#[no_mangle]
pub extern "C" fn sx_tree_json() -> i32 {
    let json = with(|st| st.tree.as_ref().map(|t| t.to_json(0)));
    match json {
        Some(s) => {
            put_out(s.as_bytes());
            0
        }
        None => fail("no state tree yet"),
    }
}

fn model(t: &Node) -> String {
    let info = crate::device_info(t);
    let (lit, unlit) = crate::brightness(t);
    let mut s = String::with_capacity(16 << 10);
    s.push('{');

    s.push_str(&format!(
        "\"device\":{{\"firmware\":{},\"serial\":{},\"mixerBuild\":{},\"lit\":{},\"unlit\":{}}},",
        json_str(&info.firmware),
        json_str(&info.serial),
        json_str(&info.mixer_build),
        lit.map(|v| v.to_string()).unwrap_or("null".into()),
        unlit.map(|v| v.to_string()).unwrap_or("null".into()),
    ));

    // A tree whose tables are the expected width is a tree you can address,
    // whatever its root child count. Surface both, and any anomaly loudly.
    s.push_str(&format!("\"rootChildren\":{},", t.children.len()));
    let anomalies: Vec<String> = Node::EXPECTED_ROWS
        .iter()
        .filter_map(|(ty, _)| {
            t.table_anomaly(ty)
                .map(|(got, want)| format!("[{},{},{}]", json_str(ty), got, want))
        })
        .collect();
    s.push_str(&format!("\"anomalies\":[{}],", anomalies.join(",")));

    let preset = t
        .table(crate::TYPE_AUDIO)
        .first()
        .and_then(|&i| t.child(&[i]))
        .and_then(|n| n.get("activeStreamerXMixPreset"));
    s.push_str(&format!("\"preset\":{},", v_json(preset)));

    // Only one of mic / headset / wireless is read at a time.
    let selected = t
        .table(crate::TYPE_SYSTEM)
        .first()
        .and_then(|&i| t.child(&[i]))
        .and_then(|n| n.get("systemChannelSelected"));
    s.push_str(&format!("\"selected\":{},", v_json(selected)));
    s.push_str(&format!("\"brightnessMax\":{},", crate::BRIGHTNESS_MAX));

    // What the mix ACTUALLY is, not what the field claims. The device does not
    // apply `activeStreamerXMixPreset` itself — the app writes the levels and
    // then the field — so the moment one fader moves, the stored field is a
    // lie. Recompute by comparing every strip against each profile's table;
    // `-1` is Custom, the honest answer for any mix nobody preset.
    let mut actual = -1;
    for (_, id, strips) in crate::PROFILES {
        let fits = strips.iter().all(|ps| {
            let Ok(mix) = crate::monitor_path(t, ps.input_id) else {
                return false;
            };
            let Some(node) = t.child(&mix) else {
                return false;
            };
            if boolean(node.get("mixLink")) != Some(ps.link) {
                return false;
            }
            let want = crate::monitor_position(&Value::Str(ps.monitor.to_string()));
            let got = node
                .get(crate::PROP_MONITOR_LEVEL)
                .and_then(crate::monitor_position);
            if !matches!((want, got), (Some(a), Some(b)) if (a - b).abs() < 5e-3) {
                return false;
            }
            let Some(channel) = (0..t.table(crate::TYPE_CHANNEL).len())
                .find(|&c| crate::channel_input(t, c) == Some(ps.input_id))
            else {
                return false;
            };
            let stream = crate::stream_path(t, channel)
                .ok()
                .and_then(|p| t.child(&p))
                .and_then(|n| num(n.get(crate::PROP_STREAM_LEVEL)));
            matches!(stream, Some(v) if (v - ps.stream).abs() < 5e-3)
        });
        if fits {
            actual = *id;
            break;
        }
    }
    s.push_str(&format!("\"presetActual\":{},", actual));
    let names: Vec<String> = crate::PROFILES
        .iter()
        .map(|(n, id, _)| format!("{{\"name\":{},\"id\":{}}}", json_str(n), id))
        .collect();
    s.push_str(&format!("\"profiles\":[{}],", names.join(",")));

    // ------------------------------------------------------------ strips
    let mut strips = Vec::new();
    for st in crate::strips(t).iter().filter(|s| s.is_live()) {
        let mix = crate::monitor_path(t, st.input_id).ok();
        let node = mix.as_ref().and_then(|p| t.child(p));
        let link = node.and_then(|n| boolean(n.get("mixLink")));
        let mute = node.and_then(|n| boolean(n.get("mixMute")));
        let monitor = st
            .monitor_level
            .as_deref()
            .and_then(|s| crate::monitor_position(&Value::Str(s.to_string())));
        // No preformatted dB here. These carried "streamShow"/"monitorShow" via
        // `fader::show`, and nothing ever read them: a fader has to keep
        // formatting while it is dragged, so the page calls `sx_fader_db` per
        // frame and formats there. Emitting them cost two taper lookups and two
        // allocations per strip on every model build, discarded every time.
        strips.push(format!(
            "{{\"channel\":{},\"inputId\":{},\"label\":{},\"number\":{},\
             \"stream\":{},\"monitor\":{},\
             \"link\":{},\"mute\":{},\"isHost\":{}}}",
            st.channel,
            st.input_id,
            json_str(st.label()),
            st.strip_number()
                .map(|n| n.to_string())
                .unwrap_or("null".into()),
            st.stream_level
                .map(|v| format!("{v}"))
                .unwrap_or("null".into()),
            monitor.map(|v| format!("{v}")).unwrap_or("null".into()),
            link.map(|v| v.to_string()).unwrap_or("null".into()),
            mute.map(|v| v.to_string()).unwrap_or("null".into()),
            st.input_id == crate::HOST_INPUT_ID,
        ));
    }
    s.push_str(&format!("\"strips\":[{}],", strips.join(",")));

    // ------------------------------------------------------------ inputs
    // THREE inputs have DSP, not one: mic, headset and wireless, exactly the
    // three the vendor app gives a gear icon to. Resolve each by
    // channelInputSource, never by ordinal.
    let mut inputs = Vec::new();
    for (kind, input_id) in [("mic", 0), ("headset", 1), ("wireless", 2)] {
        let Ok(raw) = channel_row(t, input_id) else {
            continue;
        };
        let Some(ch) = t.child(&[raw]) else { continue };

        let advanced = boolean(ch.get("channelAdvancedProcessing")).unwrap_or(false);
        // Inverted: the green "on" state in the app is `false` here.
        let bypassed = boolean(ch.get("channelBypassProcessing")).unwrap_or(false);

        let dials: Vec<String> = voxlab::DIALS
            .iter()
            .map(|(name, prop)| {
                let v = num(ch.get(prop)).unwrap_or(0.0);
                format!(
                    "{{\"name\":{},\"prop\":{},\"value\":{}}}",
                    json_str(name),
                    json_str(prop),
                    v
                )
            })
            .collect();

        // What the three dials imply — the device derives these itself while
        // Advanced is off, so showing them makes the macro legible instead of
        // magic.
        let d = num(ch.get("channelDepth")).unwrap_or(0.0);
        let sp = num(ch.get("channelSparkle")).unwrap_or(0.0);
        let pu = num(ch.get("channelPunch")).unwrap_or(0.0);
        // What the dials derive with all three at ZERO. That, not the factory
        // chain, is the baseline a user means by "the dials are doing nothing":
        // zeroed dials still set real values (Big Bottom 0%, a -14 dB
        // threshold), they are simply not CONTRIBUTING anything.
        let at_zero = voxlab::expand(0.0, 0.0, 0.0).unwrap_or_default();
        let zero_of = |prop: &str| at_zero.iter().find(|(p, _)| *p == prop).map(|&(_, v)| v);
        let derived: Vec<String> = voxlab::expand(d, sp, pu)
            .unwrap_or_default()
            .iter()
            .map(|(prop, v)| {
                format!(
                    "{{\"prop\":{},\"value\":{},\"show\":{},\"atZero\":{}}}",
                    json_str(prop),
                    v,
                    json_str(&dsp::show(prop, *v).unwrap_or_default()),
                    zero_of(prop)
                        .map(|z| format!("{z}"))
                        .unwrap_or_else(|| "null".into())
                )
            })
            .collect();

        let mut groups = Vec::new();
        for (group, props) in dsp::CHAIN {
            let mut params = Vec::new();
            for prop in *props {
                let raw_v = ch.get(prop);
                let entry = match raw_v {
                    Some(Value::Bool(b)) => format!(
                        "{{\"prop\":{},\"kind\":\"bool\",\"on\":{}}}",
                        json_str(prop),
                        b
                    ),
                    Some(Value::Double(v)) => {
                        // The real-unit numbers, not just the formatted string:
                        // a UI that draws an EQ curve or a compressor knee needs
                        // Hz and dB as numbers, and deriving them in JavaScript
                        // would put a second copy of the measured curves there.
                        let real = |x: f64| {
                            dsp::to_unit(prop, x)
                                .map(|(r, _)| format!("{r}"))
                                .unwrap_or_else(|| "null".into())
                        };
                        // A ratio has no unit. `Unit::suffix()` returns ":1"
                        // because `show` renders "2.2:1" as one string; a UI
                        // that prints the unit separately must not repeat it.
                        let unit = match dsp::to_unit(prop, *v).map(|(_, u)| u) {
                            Some(dsp::Unit::Ratio) | Some(dsp::Unit::Pan) | None => "",
                            Some(u) => u.suffix(),
                        };
                        format!(
                            "{{\"prop\":{},\"kind\":\"range\",\"value\":{},\"show\":{},\
                             \"at0\":{},\"at1\":{},\"real\":{},\"realAt0\":{},\
                             \"realAt1\":{},\"unit\":{},\"factory\":{}}}",
                            json_str(prop),
                            v,
                            json_str(&dsp::show(prop, *v).unwrap_or_default()),
                            json_str(&dsp::show(prop, 0.0).unwrap_or_default()),
                            json_str(&dsp::show(prop, 1.0).unwrap_or_default()),
                            real(*v),
                            real(0.0),
                            real(1.0),
                            json_str(unit),
                            dsp::factory(prop)
                                .map(|f| format!("{f}"))
                                .unwrap_or_else(|| "null".into()),
                        )
                    }
                    other => format!(
                        "{{\"prop\":{},\"kind\":\"other\",\"value\":{}}}",
                        json_str(prop),
                        v_json(other)
                    ),
                };
                params.push(entry);
            }
            groups.push(format!(
                "{{\"name\":{},\"switch\":{},\"params\":[{}]}}",
                json_str(group),
                json_str(props.first().copied().unwrap_or("")),
                params.join(",")
            ));
        }

        // Preamp gain lives on INPUTSOURCE, in whole dB, and which field is
        // live depends on the input mode.
        let (gain, gain_prop, instrument, phantom) = match inputsource_row(t, input_id)
            .ok()
            .and_then(|r| t.child(&[r]))
        {
            Some(n) => {
                let instrument = matches!(n.get("inputMicrophoneType"), Some(Value::Int(1)));
                let prop = if instrument {
                    "inputInstrumentGain"
                } else {
                    "inputMicrophoneGain"
                };
                let phantom = matches!(n.get("inputPower"), Some(Value::Int(v)) if *v != 0);
                (v_json(n.get(prop)), prop, instrument, phantom)
            }
            None => ("null".to_string(), "", false, false),
        };

        inputs.push(format!(
            "{{\"kind\":{},\"inputId\":{},\"advanced\":{},\"bypassed\":{},\
             \"gain\":{},\"gainProp\":{},\"instrument\":{},\"phantom\":{},\
             \"gainMin\":{},\"gainMax\":{},\
             \"dials\":[{}],\"derived\":[{}],\"chain\":[{}]}}",
            json_str(kind),
            input_id,
            advanced,
            bypassed,
            gain,
            json_str(gain_prop),
            instrument,
            phantom,
            crate::GAIN_MIN_DB,
            crate::GAIN_MAX_DB,
            dials.join(","),
            derived.join(","),
            groups.join(",")
        ));
    }
    s.push_str(&format!("\"inputs\":[{}]", inputs.join(",")));

    s.push('}');
    s
}
