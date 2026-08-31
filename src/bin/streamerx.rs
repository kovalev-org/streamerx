//! `streamerx` — command line control for the RØDE Streamer X.

use std::time::Duration;
use streamerx::vt::{Node, Seg, Value};
use streamerx::{hid, Event, Streamer};
use streamerx::{
    input_label, monitor_level, monitor_path, monitor_position, stream_path, strips,
    PROP_MONITOR_LEVEL, PROP_STREAM_LEVEL, TYPE_CHANNEL, TYPE_MIX, TYPE_STREAM_MIX,
};

const USAGE: &str = "\
streamerx — control a RØDE Streamer X over vendor HID

USAGE:
    streamerx list                       enumerate RØDE HID nodes
    streamerx dump [--json]              read the device's full state tree
    streamerx map                        one line per root child (index -> type)
    streamerx get <path> [prop]          read a node or a single property
    streamerx set <path> <prop> <value>  write one property
    streamerx watch [seconds]            print the changes the device originates
    streamerx batch                      read `PATH PROP VALUE` lines from stdin
    streamerx link INPUTID [on|off]      unlink to make the monitor fader live
    streamerx mute INPUTID [on|off]      mute in the headphones only
    streamerx profile [NAME]             apply an audio configuration profile
    streamerx gain [INPUT] [dB]          preamp level, in dB
    streamerx instrument [on|off]        mic level vs instrument level (mic only)
    streamerx phantom [on|off]           P48 phantom power (mic only)
    streamerx micmute [on|off|toggle]    front-panel mic mute (all mic inputs)
    streamerx dsp [INPUT]                that channel's whole DSP chain
    streamerx processing [INPUT] [on|off]  effects on, or bypassed
    streamerx advanced [INPUT] [on|off]    direct parameter editing vs VoxLab
    streamerx voxlab [INPUT] [D S P]       the three VoxLab dials, 0..1

INPUT is `mic`, `headset` or `wireless`, and defaults to `mic`. All three have
their OWN full DSP chain and their OWN preamp gain — the same parameters on a
different row, `CHANNEL{0|1|2}` and `INPUTSOURCE{0|1|2}`. MEASURED 2026-08-22
against the vendor app; `docs/dsp.md`.

THE UNIT ITSELF — the vendor app's gear icon, replicated:
    streamerx info                       firmware, serial, mixer build, health
    streamerx brightness                 button-LED levels, lit and unlit
    streamerx brightness ACTIVE INACTIVE set both, 0..255 (all eight pads)
    streamerx brightness active N        set just the lit level
    streamerx brightness inactive N      set just the unlit level
    streamerx reset --yes                FACTORY RESET. Clears mixer settings,
                                         SMART Pads and unit configuration, then
                                         reboots. `dump` first — that file is the
                                         only record of what you had.

MIXER — the tables are resolved for you, so no index arithmetic:
    streamerx mixer                      table of channel, input, indices, levels
    streamerx monitor <inputId> [0..1]   get/set a strip's monitor fader
    streamerx stream <channel> [0..1]    get/set a strip's stream-mix fader

KEEP THE HID ENDPOINT POLLED. MEASURED 2026-08-22 (docs/kernel-quirk.md):
once any HELLO has been sent since boot, the device pushes a report on its
vendor interrupt-IN endpoint on every physical panel event. Linux polls that
endpoint only while some process holds the hidraw node open — usbhid kills the
URB on the last close. Touch the FRONT PANEL with nothing open and the report is
never collected: the control task wedges and pads, encoder and mute buttons all
go dead until a reboot. The wedge is Linux-only; Windows keeps the endpoint
polled from plug to unplug and never hits it.

It is NOT a HELLO budget — that earlier model was a confound. One HELLO with
nothing polling wedges on the next touch; five HELLOs with a handle held survive.
The only thing that matters is whether the endpoint is being polled at the
instant of a panel event.

Set the quirk once and every command here is safe, bare or batched, with no
write limit:

    usbhid.quirks=0x19f7:0x0038:0x400

on the kernel command line, or in /etc/modprobe.d when usbhid is a module (which
needs no reboot). docs/kernel-quirk.md has all three ways. Any process that holds
the node open works too, for as long as it runs — `streamerx watch`, or a
program built on the library, which holds a session for its whole life.

Once wedged, reads fail — treat the first `device did not send its state tree` as
the wedge, not a blip. A read that SUCCEEDS is weak evidence: it says the device
answered a moment ago, nothing more. Only the operator can see the panel.

CHECK THE TABLE WIDTHS, NOT THE CHILD COUNT. Root child counts of 221, 222, 233
and 240 have all been seen on one device; 221 is the factory tree. Most of that
variation is harmless — the vendor app appends RØDECaster Pro singletons past the
end of every addressed table, so no row moves. Only the 240-shaped tree adds a
real row to seven tables (MIX 121 against 120, STREAMERXSTREAMMIX 13 against 12,
and so on), and there every row number past the extra one is off by one. That
state announces itself: `streamerx map` checks each table's width for you, and a
tree that passes is a tree you can address whatever its child count. Power-cycle
if the widths are wrong. `docs/addressing.md`.

PATH is a chain of segments separated by `/`. A segment is one of:

    MIX{70}      TYPE{n} — row n of that type's TABLE: the nth node of that type
                 in document order. PREFERRED. A table is EVERY node of its type
                 and it is often split across several runs of siblings — MIX's
                 120 rows are raw 49 plus 74..192 — so rows are counted, never
                 spanned, and nothing in the gaps is skipped.
    MIX[70]      TYPE[n] — the same node. The two spellings once meant different
                 rules, back when TYPE{n} subtracted a block of children read as
                 the RØDECaster App's insertions; nothing is subtracted now.
                 Kept so old notes still parse; write {n}.
    183          a raw child index — valid only for the session it came from,
                 because the tree gains and loses children between sessions.
                 Fine to quote as dated evidence, never to keep as an address.

    STREAMERXSTREAMMIX{4}        the host PC's stream send (measured: zeroing
                                 it drops the PC's audio by 29.89 dB)
    MIX{70}                      monitor fader of input 7
    SOUNDPADS{0}/PAD{5}          pad 6

VALUE is typed by prefix, or guessed when unprefixed:
    d:0.5   double        i:12   int32
    b:true  bool          s:txt  string

EXAMPLES:
    streamerx mixer
    streamerx monitor 7 0.5      USB 1 monitor fader to half
    streamerx stream 4 0.0       USB 1 stream send off (the loopback fix)
    streamerx set 'STREAMERXSTREAMMIX{4}' streammixmixLevel d:0.0

UNOFFICIAL, and unaffiliated with RØDE. Reverse engineered from one device's own
USB traffic; there is no vendor specification behind it. This writes directly to
your hardware, including to fields no vendor interface exposes — USE AT YOUR OWN
RISK, with no warranty. Read docs/hazards.md, and `streamerx dump > before.json`
before anything that writes.
";

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn parse_path(s: &str) -> Result<Vec<Seg>, String> {
    s.split('/')
        .filter(|p| !p.is_empty())
        .map(|p| Seg::parse(p).map_err(|e| e.to_string()))
        .collect()
}

/// The one place `on`/`off` is decided.
///
/// It used to be written two ways. Four commands used a loose
/// `matches!(v, "on" | "true" | "1")`, which quietly reads **anything else** as
/// *off* — `streamerx phantom yes` turned phantom power off and said it had
/// done what you asked. Two commands rejected garbage properly. Rejecting is
/// right: these all drive hardware.
fn on_off(s: &str) -> Result<bool, String> {
    match s {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        other => Err(format!("expected `on` or `off`, got {other:?}")),
    }
}

fn parse_value(s: &str) -> Result<Value, String> {
    if let Some(rest) = s.strip_prefix("d:") {
        return rest.parse().map(Value::Double).map_err(|e| e.to_string());
    }
    if let Some(rest) = s.strip_prefix("i:") {
        return rest.parse().map(Value::Int).map_err(|e| e.to_string());
    }
    if let Some(rest) = s.strip_prefix("b:") {
        return match rest {
            "true" | "1" => Ok(Value::Bool(true)),
            "false" | "0" => Ok(Value::Bool(false)),
            _ => Err(format!("bad bool {rest:?}")),
        };
    }
    if let Some(rest) = s.strip_prefix("s:") {
        return Ok(Value::Str(rest.to_string()));
    }
    match s {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        _ => {
            if let Ok(i) = s.parse::<i32>() {
                Ok(Value::Int(i))
            } else if let Ok(d) = s.parse::<f64>() {
                Ok(Value::Double(d))
            } else {
                Ok(Value::Str(s.to_string()))
            }
        }
    }
}

fn node_summary(n: &Node) -> String {
    let props: Vec<String> = n
        .props
        .iter()
        .map(|(k, v)| format!("{k}={}", v.to_json()))
        .collect();
    format!("{} {}", n.name, props.join(" "))
}

fn shown(v: &Option<Value>) -> String {
    v.as_ref()
        .map(|v| v.to_json())
        .unwrap_or_else(|| "<absent>".into())
}

/// Is Linux configured to keep the vendor interrupt-IN endpoint polled with no
/// process holding the node open? That is the `HID_QUIRK_ALWAYS_POLL` (0x400)
/// quirk for 19f7:0038. Without it, `usbhid` kills the URB on the last close,
/// so a bare command leaves the endpoint unpolled when it exits and the next
/// physical panel event wedges the device (`docs/kernel-quirk.md`).
///
/// Matched on the device id *and* the 0x400 bit: any other quirk set on this
/// VID:PID would otherwise read as protection.
fn always_poll_quirk_present() -> bool {
    std::fs::read_to_string("/sys/module/usbhid/parameters/quirks")
        .map(|s| quirks_list_polls_streamer_x(&s))
        .unwrap_or(false)
}

/// The parsing half of [`always_poll_quirk_present`], split out so it can be
/// tested without a kernel. The parameter is a comma-separated list of
/// `0xVVVV:0xPPPP:0xFLAGS`, padded with `(null)` entries.
///
/// **Each field is parsed as a number, not matched as a string.** The kernel
/// reads this with `sscanf("0x%hx:0x%hx:0x%x")`, which happily accepts
/// `0x19f7:0x38:0x400` — a fully working quirk that a `0x0038` string match
/// calls absent, turning the one warning that stands between the operator and a
/// wedged panel into noise on a correctly configured machine.
fn quirks_list_polls_streamer_x(param: &str) -> bool {
    let hex = |s: &str| {
        let s = s.trim();
        u32::from_str_radix(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?, 16).ok()
    };
    param.split(',').any(|entry| {
        let mut f = entry.split(':');
        let (Some(v), Some(p), Some(q), None) = (f.next(), f.next(), f.next(), f.next()) else {
            return false;
        };
        hex(v) == Some(hid::VENDOR_RODE as u32)
            && hex(p) == Some(hid::PRODUCT_STREAMER_X as u32)
            && hex(q).is_some_and(|bits| bits & hid::QUIRK_ALWAYS_POLL != 0)
    })
}

/// Is some other process already holding the device's hidraw node open, keeping
/// the endpoint polled? A `streamerx watch`, a program built on the library, or
/// anything else — if a handle is held, this command's own open/close cannot
/// drop polling to zero, so the panel is safe and the warning would be a false
/// alarm. Scans `/proc/*/fd` for a symlink to `dev`, ignoring our own pid.
fn another_process_holds(dev: &std::path::Path) -> bool {
    let me = std::process::id().to_string();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return false;
    };
    for p in procs.flatten() {
        let name = p.file_name();
        let pid = name.to_string_lossy();
        if pid == me || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(fds) = std::fs::read_dir(p.path().join("fd")) {
            for fd in fds.flatten() {
                if std::fs::read_link(fd.path())
                    .map(|t| t == dev)
                    .unwrap_or(false)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Open a session, warning first if this command will leave the device's HID
/// endpoint unpolled when it exits.
///
/// Every command here opens the device, does its work and closes. MEASURED
/// (`docs/kernel-quirk.md`): once any message has been sent since
/// boot, a physical panel event that lands while nothing holds the node open has
/// no URB to be collected into, and the front panel wedges until a reboot. Two
/// things make that impossible — the kernel polling for itself via the
/// `HID_QUIRK_ALWAYS_POLL` quirk, or some other process holding a handle — so
/// the warning fires only when neither is true.
fn open_device() -> Result<Streamer, Box<dyn std::error::Error>> {
    // Order matters: the quirk check is one small file, `another_process_holds`
    // walks every fd of every process. On the configuration this project
    // recommends the cheap check short-circuits the expensive one.
    if !always_poll_quirk_present() && !hid::find().ok().is_some_and(|p| another_process_holds(&p))
    {
        eprintln!(
            "warning: nothing will poll the device's HID endpoint after this command \
             exits — no usbhid ALWAYS_POLL quirk, and no other process holding the \
             node open. Touching the front panel can then wedge it until a reboot. \
             Fix: set usbhid.quirks=0x19f7:0x0038:0x400 on the kernel command line \
             (or via modprobe.d, which needs no reboot). See docs/kernel-quirk.md, \
             which has all three ways to apply it."
        );
    }
    Ok(Streamer::open_default()?)
}

/// Write one property and prove it landed.
///
/// The device never ACKs a write, so the only confirmation is a fresh read. The
/// path is *re-resolved* against that fresh tree rather than reused: a sync can
/// come back with a different node layout, and comparing a new raw index
/// against an old one is how the addressing bug produced "successful" writes to
/// the wrong cell.
fn write_verified(
    dev: &mut Streamer,
    tree: &Node,
    locate: &dyn Fn(&Node) -> Result<Vec<usize>, String>,
    prop: &str,
    value: Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = locate(tree)?;
    let before = tree.child(&path).ok_or("no such node")?.get(prop).cloned();
    println!("before: {prop} = {}", shown(&before));

    dev.set(&path, prop, value.clone())?;
    std::thread::sleep(Duration::from_millis(300));

    let fresh = dev.sync()?;
    let after = locate(&fresh)
        .ok()
        .and_then(|p| fresh.child(&p).and_then(|n| n.get(prop)).cloned());
    println!("after:  {prop} = {}", shown(&after));

    if after.as_ref() == Some(&value) {
        println!("OK — device accepted the change");
        Ok(())
    } else {
        Err("device did not take the value (read-back differs)".into())
    }
}

/// The three inputs the vendor app gives a gear icon to: the combo jack, the
/// 3.5 mm headset and the wireless receiver. MEASURED 2026-08-22, driving all
/// three panels in the app with usbmon capturing: each one is a full DSP
/// channel of its own, and the app writes the SAME property names on a
/// different row per input. The other four strips — SMART pads, HDMI, USB 1,
/// USB 2 — have no gear icon and no processing.
const INPUTS: [(&str, i32); 3] = [("mic", 0), ("headset", 1), ("wireless", 2)];

/// Only the three names, never a bare number: `streamerx gain 0` has to keep
/// meaning "set the mic gain to 0 dB", not "read input 0".
fn parse_input(s: &str) -> Option<i32> {
    INPUTS.iter().find(|(n, _)| *n == s).map(|(_, id)| *id)
}

fn input_name(id: i32) -> &'static str {
    INPUTS
        .iter()
        .find(|(_, i)| *i == id)
        .map(|(n, _)| *n)
        .unwrap_or("?")
}

/// `streamerx processing headset on` — an optional input name in front of the
/// rest of the arguments. Returns the `inputId` and what is left after it.
fn split_input(args: &[String]) -> (i32, &[String]) {
    match args.get(1).map(String::as_str).and_then(parse_input) {
        Some(id) => (id, &args[2..]),
        None => (0, &args[1..]),
    }
}

/// The three VoxLab dials off the command line, or `None` for the read-only
/// form that takes no dials.
///
/// Depends on nothing but `argv`, so it runs **before** the device is opened:
/// a session costs a HELLO and a ~60 KB tree sync, and on Linux every session
/// opened and closed is another chance to leave the vendor interrupt-IN
/// endpoint unpolled at the instant of a panel event (`docs/kernel-quirk.md`).
/// A typo should not cost either.
///
/// Called from [`preflight`], which is where that guarantee lives for every
/// command rather than for whichever ones somebody remembered.
fn parse_dials(a: &[String]) -> Result<Option<[f64; 3]>, String> {
    if a.is_empty() {
        return Ok(None);
    }
    if a.len() != streamerx::voxlab::DIALS.len() {
        return Err(
            "voxlab takes three numbers 0..1: DEPTH SPARKLE PUNCH\n       \
(optionally after an input name: `voxlab headset 0.6 0.6 0.6`)"
                .into(),
        );
    }
    let mut out = [0.0; 3];
    for ((slot, s), (name, _)) in out.iter_mut().zip(a).zip(streamerx::voxlab::DIALS) {
        *slot = parse_unit(name, s)?.0;
    }
    Ok(Some(out))
}

/// The row of `ty` whose `key` property equals `id`.
///
/// Both tables carry their own identity — `CHANNEL.channelInputSource` and
/// `INPUTSOURCE.inputId` — so read it rather than assuming row *n* is input
/// *n*. It happens to hold on this firmware; the project's standing rule is
/// still to read the property.
fn row_by_property(tree: &Node, ty: &str, key: &str, id: i32) -> Result<Vec<usize>, String> {
    tree.table(ty)
        .into_iter()
        .find(|&i| tree.child(&[i]).and_then(|n| n.get(key)) == Some(&Value::Int(id)))
        .map(|i| vec![i])
        .ok_or_else(|| format!("no {ty} row with {key} = {id}"))
}

/// `MIX 120 rows: 49, 74..192` — the row count and the runs of siblings the
/// table is split across. The split is normal: a table is every node of its
/// type in document order and the device interleaves other children freely.
/// A row count that is not a power-cycled device's is flagged loudly, because
/// then the row numbers are the thing that cannot be trusted.
fn table_span(tree: &Node, ty: &str) -> String {
    let rows = tree.table(ty);
    if rows.is_empty() {
        return format!("{ty} <none>");
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for i in rows.iter().copied() {
        match runs.last_mut() {
            Some(last) if last.1 + 1 == i => last.1 = i,
            _ => runs.push((i, i)),
        }
    }
    let runs: Vec<String> = runs
        .iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}..{b}")
            }
        })
        .collect();
    let warn = match tree.table_anomaly(ty) {
        Some((found, want)) => format!(" !! {found} rows, a power-cycled device has {want}"),
        None => String::new(),
    };
    format!("{ty} {} rows: {}{warn}", rows.len(), runs.join(", "))
}

fn print_mixer(tree: &Node) {
    println!(
        "root {:?}: {} children\ntables: {} | {} | {}",
        tree.name,
        tree.children.len(),
        table_span(tree, TYPE_MIX),
        table_span(tree, TYPE_STREAM_MIX),
        table_span(tree, TYPE_CHANNEL),
    );
    println!(
        "\n{:>5}  {:>2}  {:>5}  {:<15}  {:>6}  {:>7}  {:>10}  {:>13}",
        "strip", "ch", "input", "source", "stream", "monitor", "stream lvl", "monitor lvl"
    );
    let idx = |i: Option<usize>| i.map(|i| i.to_string()).unwrap_or_else(|| "-".into());
    for s in strips(tree) {
        println!(
            "{:>5}  {:>2}  {:>5}  {:<15}  {:>6}  {:>7}  {:>10}  {:>13}",
            s.strip_number()
                .filter(|_| s.is_live())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".into()),
            s.channel,
            s.input_id,
            if s.is_live() {
                s.label()
            } else {
                "(not a strip)"
            },
            idx(s.stream),
            // suppress the monitor cell on a non-strip: channel 9 resolves to
            // channel 6's cell and printing it invites a duplicate write
            if s.is_live() {
                idx(s.monitor)
            } else {
                "-".into()
            },
            s.stream_level
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
            s.monitor_level.clone().unwrap_or_else(|| "-".into()),
        );
    }
    println!(
        "\nstream index = {TYPE_STREAM_MIX}{{channel}}, monitor index = {TYPE_MIX}{{input * 10}}\n\
         (a row is the nth node of its type in document order. All seven strips are\n\
         MEASURED: every fader was moved in the vendor app with usbmon capturing,\n\
         and the app writes exactly these nodes. Channels 7..9 are not strips — the\n\
         app never addresses them, and channel 9 duplicates channel 6's input id.\n\
         The monitor cell only works while mixLink is false: see `streamerx link`.)"
    );
}

/// A normalised 0..1 value off the command line. `what` names it in the error.
///
/// Returned as text as well as a number so the exact digits the user typed
/// survive into the `"position|anchor"` string.
fn parse_unit<'a>(what: &str, s: &'a str) -> Result<(f64, &'a str), String> {
    let t = s.trim();
    let v: f64 = t.parse().map_err(|_| format!("{s:?} is not a number"))?;
    if !(0.0..=1.0).contains(&v) {
        return Err(format!("{what} {v} is outside 0..1"));
    }
    Ok((v, t))
}

/// A fader position: a bare number, 0..1.
fn parse_position(s: &str) -> Result<(f64, &str), String> {
    parse_unit("fader position", s)
}

/// A preamp gain in whole dB, refused outside the range the hardware has.
///
/// Shared by [`preflight`] and the `gain` arm so the range and the sentence
/// explaining it cannot drift apart.
fn parse_gain_db(v: &str) -> Result<i32, String> {
    let db: i32 = v
        .parse()
        .map_err(|_| "gain takes a whole number of dB".to_string())?;
    streamerx::gain_db(db).ok_or_else(|| {
        format!(
            "gain {db} dB is outside {}..{}. The device would store it without complaint \
and that tells you nothing about what the preamp did.",
            streamerx::GAIN_MIN_DB,
            streamerx::GAIN_MAX_DB
        )
    })
}

/// One button-LED brightness level. Shared by [`preflight`] and the
/// `brightness` arm, for the same reason as [`parse_gain_db`].
fn parse_brightness(s: &str) -> Result<i32, String> {
    let v: i32 = s
        .parse()
        .map_err(|_| format!("{s:?} is not a whole number"))?;
    if !(0..=streamerx::BRIGHTNESS_MAX).contains(&v) {
        return Err(format!(
            "brightness {v} is outside 0..{}. The device would store it without complaint \
and that tells you nothing about what the LEDs do.",
            streamerx::BRIGHTNESS_MAX
        ));
    }
    Ok(v)
}

/// Everything a command can be rejected for **from `argv` alone**, decided
/// before the device is opened.
///
/// Opening a session costs a HELLO and a ~60 KB tree sync, and on Linux every
/// session opened and closed is another chance to leave the vendor interrupt-IN
/// endpoint unpolled at the instant of a panel event (`docs/kernel-quirk.md`).
/// A typo should cost neither. Measured: rejecting here takes 2-3 ms against
/// ~180 ms for a command that reaches the device.
///
/// **One function rather than a guard in each of seventeen match arms**, for two
/// reasons. It is the only way the property holds for *every* command instead of
/// whichever ones somebody remembered — the arms had drifted into exactly that,
/// with two commands checking early and nine not. And a single pure function
/// over `&[String]` is testable without hardware, where a guard buried in a
/// match arm is not.
///
/// It deliberately **re-does** parsing the arms also do. Argv is three or four
/// short strings, so doing it twice is free, and the alternative — threading
/// parsed values into every arm of a 1000-line match — is a far larger change
/// with far more room to break something. The rule to keep is: if an arm can
/// reject an argument without the tree, that rejection belongs here too.
fn preflight(cmd: &str, args: &[String]) -> Result<(), String> {
    // `args[0]` is the command itself, so user arguments start at 1.
    let arg = |n: usize| args.get(n).map(String::as_str);

    // The three DSP-ish families take an optional input name first; strip it
    // the same way the arms do, so `voxlab headset 0.6 0.6 0.6` lines up.
    let (input, rest) = split_input(args);

    match cmd {
        "get" => {
            parse_path(arg(1).ok_or("get needs a PATH")?)?;
        }
        "set" => {
            parse_path(arg(1).ok_or("set needs a PATH")?)?;
            arg(2).ok_or("set needs a PROP")?;
            parse_value(arg(3).ok_or("set needs a VALUE")?)?;
        }
        "monitor" | "mute" | "link" => {
            arg(1)
                .ok_or(format!("{cmd} needs an INPUTID (see `streamerx mixer`)"))?
                .parse::<i32>()
                .map_err(|_| "INPUTID must be a number")?;
            match (cmd, arg(2)) {
                (_, None) => {}
                ("monitor", Some(v)) => {
                    parse_unit("fader position", v)?;
                }
                (_, Some(v)) => {
                    on_off(v)?;
                }
            }
        }
        "stream" => {
            arg(1)
                .ok_or("stream needs a CHANNEL (see `streamerx mixer`)")?
                .parse::<i32>()
                .map_err(|_| "CHANNEL must be a number")?;
            if let Some(v) = arg(2) {
                parse_unit("fader position", v)?;
            }
        }
        // Silently substituting the default for a typo is its own small
        // betrayal: `watch abc` used to watch for 30 s and say nothing.
        "watch" => {
            if let Some(v) = arg(1) {
                v.parse::<u64>()
                    .map_err(|_| format!("{v:?} is not a number of seconds"))?;
            }
        }
        "brightness" => match (arg(1), arg(2)) {
            (None, _) => {}
            (Some("active" | "inactive"), Some(v)) => {
                parse_brightness(v)?;
            }
            (Some("active" | "inactive"), None) => {
                return Err("`brightness active` / `inactive` needs a level".into())
            }
            (Some(a), Some(b)) => {
                parse_brightness(a)?;
                parse_brightness(b)?;
            }
            (Some(a), None) => {
                parse_brightness(a)?;
            }
        },
        "micmute" => {
            if let Some(v) = arg(1) {
                if v != "toggle" {
                    on_off(v).map_err(|_| "micmute takes on, off or toggle")?;
                }
            }
        }
        "profile" => {
            if let Some(name) = arg(1) {
                let name = name.to_lowercase();
                if !streamerx::PROFILES.iter().any(|(n, _, _)| *n == name) {
                    return Err(format!(
                        "unknown profile {name:?}; try one of: {}",
                        streamerx::PROFILES
                            .iter()
                            .map(|(n, _, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
        "processing" | "advanced" => {
            if let Some(v) = rest.first() {
                on_off(v)?;
            }
        }
        "voxlab" => {
            parse_dials(rest)?;
        }
        "instrument" | "phantom" => {
            // Only the combo jack has these, and that is decidable from argv.
            if input != 0 {
                return Err(format!(
                    "`{cmd}` is a combo-jack control: only the mic input has a mic/instrument \
level switch\n       and phantom power. The app offers neither on the {} panel.",
                    input_name(input)
                ));
            }
            if let Some(v) = rest.first() {
                on_off(v)?;
            }
        }
        "gain" => {
            if let Some(v) = rest.first() {
                parse_gain_db(v)?;
            }
        }
        // `dsp`, `list`, `dump`, `map`, `mixer`, `info`, `batch` and `reset`
        // take nothing that can be wrong before the tree is in hand.
        _ => {}
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");

    // Before anything opens the device. See `preflight`.
    preflight(cmd, &args)?;

    match cmd {
        "" | "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }

        "list" => {
            let c = hid::candidates();
            if c.is_empty() {
                println!("no RØDE HID devices found");
            }
            for d in &c {
                println!(
                    "{}  {:04x}:{:04x}  {:<40}  {}",
                    d.path.display(),
                    d.vendor,
                    d.product,
                    d.name,
                    if d.is_vendor_collection {
                        "VENDOR (use this)"
                    } else {
                        "other collection"
                    }
                );
            }
            println!("\nselected: {}", hid::find()?.display());
            Ok(())
        }

        "dump" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            println!("{}", tree.to_json(0));
            Ok(())
        }

        "map" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            println!("root {:?}: {} children", tree.name, tree.children.len());
            // Row counts against a power-cycled device. This is the check
            // worth running: a tree that has grown a child addresses one node
            // off past wherever the extra one sits, and which one it is is
            // unresolved.
            let bad: Vec<String> = Node::EXPECTED_ROWS
                .iter()
                .filter_map(|(ty, want)| {
                    tree.table_anomaly(ty)
                        .map(|(found, _)| format!("  {ty}: {found} rows, expected {want}"))
                })
                .collect();
            if bad.is_empty() {
                println!("row counts match a power-cycled device");
            } else {
                println!("ROW COUNTS DIFFER FROM A POWER-CYCLED DEVICE:");
                for line in &bad {
                    println!("{line}");
                }
                println!(
                    "row numbers past the extra child are unreliable — power-cycle and\n\
                     dump again before writing anything."
                );
            }
            for (i, c) in tree.children.iter().enumerate() {
                // The raw index and the row it is. Every child of a table's
                // type is a row of that table, so there is one address here,
                // not two — `TYPE[n]` names the same node as `TYPE{n}`.
                let row = tree.ordinal_of(i).unwrap_or(0);
                println!("[{i:3}] {}{{{row}}}  {}", c.name, node_summary(c));
            }
            Ok(())
        }

        "get" => {
            let segs = parse_path(args.get(1).ok_or("get needs a PATH")?)?;
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let path = tree.resolve(&segs)?;
            let node = tree.child(&path).ok_or("no such node")?;
            match args.get(2) {
                Some(prop) => {
                    let v = node.get(prop).ok_or("no such property")?;
                    println!("{}", v.to_json());
                }
                None => println!("{}", node.to_json(0)),
            }
            Ok(())
        }

        "set" => {
            let segs = parse_path(args.get(1).ok_or("set needs a PATH")?)?;
            let prop = args.get(2).ok_or("set needs a PROP")?;
            let value = parse_value(args.get(3).ok_or("set needs a VALUE")?)?;

            let mut dev = open_device()?;
            let tree = dev.sync()?;
            // Resolve symbolic segments against the tree we just read: raw
            // indices shift when the device adds or drops table rows.
            write_verified(
                &mut dev,
                &tree,
                &|t: &Node| t.resolve(&segs).map_err(|e| e.to_string()),
                prop,
                value,
            )
        }

        "mixer" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            print_mixer(&tree);
            Ok(())
        }

        // The monitor fader is addressed by *input id*, not by channel: MIX row
        // `input * 10`. MEASURED for input 7 by listening bisection, in the
        // mutated 240-child tree where it was raw 147 — document position 71
        // there, 70 on a power-cycled device. Which column of the grid that is,
        // and what the other nine do, is unresolved.
        "monitor" => {
            let input_id: i32 = args
                .get(1)
                .ok_or("monitor needs an INPUTID (see `streamerx mixer`)")?
                .parse()
                .map_err(|_| "INPUTID must be a number")?;
            let locate = move |t: &Node| monitor_path(t, input_id).map_err(|e| e.to_string());

            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let cell = input_id.max(0) as usize * streamerx::MIX_ROW_STRIDE;
            let path = locate(&tree)?;
            println!(
                "input {input_id} ({})  {TYPE_MIX}{{{cell}}} -> raw {}",
                input_label(input_id),
                path.first().copied().unwrap_or(0)
            );

            match args.get(2) {
                None => {
                    let v = tree
                        .child(&path)
                        .and_then(|n| n.get(PROP_MONITOR_LEVEL))
                        .cloned();
                    let pos = v.as_ref().and_then(monitor_position);
                    println!(
                        "{PROP_MONITOR_LEVEL} = {}{}",
                        shown(&v),
                        pos.map(|p| format!("  (position {p})")).unwrap_or_default()
                    );
                    Ok(())
                }
                Some(arg) => {
                    // MEASURED 2026-08-20: while mixLink is true the firmware
                    // IGNORES mixLevelWithAnchor and the channel follows its
                    // stream send for both paths. Writing the monitor level in
                    // that state reads back correctly and changes nothing you
                    // can hear - which is exactly how this project spent a day
                    // concluding the MIX table was inert.
                    if tree
                        .child(&path)
                        .and_then(|n| n.get("mixLink"))
                        .map(|v| matches!(v, Value::Bool(true)))
                        .unwrap_or(false)
                    {
                        return Err(format!(
                            "input {input_id} is LINKED: the device ignores the monitor \
fader and follows the stream send.\n       Unlink it first:  streamerx link {input_id} off"
                        )
                        .into());
                    }
                    let (_, text) = parse_position(arg)?;
                    write_verified(
                        &mut dev,
                        &tree,
                        &locate,
                        PROP_MONITOR_LEVEL,
                        monitor_level(text),
                    )
                }
            }
        }

        // The stream-mix send is addressed by *channel*, one node per channel
        // in the STREAMERXSTREAMMIX block, and is a plain double.
        "stream" => {
            let channel: usize = args
                .get(1)
                .ok_or("stream needs a CHANNEL (see `streamerx mixer`)")?
                .parse()
                .map_err(|_| "CHANNEL must be a number")?;
            let locate = move |t: &Node| stream_path(t, channel).map_err(|e| e.to_string());

            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let path = locate(&tree)?;
            let input_id = streamerx::channel_input(&tree, channel).unwrap_or(-1);
            println!(
                "channel {channel} (input {input_id}, {})  {TYPE_STREAM_MIX}{{{channel}}} -> raw {}",
                input_label(input_id),
                path.first().copied().unwrap_or(0)
            );

            match args.get(2) {
                None => {
                    let v = tree
                        .child(&path)
                        .and_then(|n| n.get(PROP_STREAM_LEVEL))
                        .cloned();
                    println!("{PROP_STREAM_LEVEL} = {}", shown(&v));
                    Ok(())
                }
                Some(arg) => {
                    let (v, _) = parse_position(arg)?;
                    write_verified(
                        &mut dev,
                        &tree,
                        &locate,
                        PROP_STREAM_LEVEL,
                        Value::Double(v),
                    )
                }
            }
        }

        "batch" => {
            // One sync, then every write. Sweeps that touch a hundred nodes are
            // unusable at two full 60 KB syncs per property.
            use std::io::BufRead;
            // Splitting a sweep across several `batch` invocations to slow it
            // down is a trap: each invocation costs another HELLO and another
            // full ~62 KB state push, so it multiplies device work instead of
            // reducing it. Send the whole thing through one session.
            //
            // There is no rate limit and no write budget. This used to pace
            // writes 10 ms apart, justified by the HELLO-count model of the
            // panel wedge — a model **withdrawn** in §16 of the investigation
            // log, where the actual variable turned out to be whether anything
            // was polling the HID endpoint. `STREAMERX_WRITE_GAP_MS` went with
            // it; a 100-line restore is a second quicker.
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let mut n = 0usize;
            for line in std::io::stdin().lock().lines() {
                let line = line?;
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() != 3 {
                    return Err(format!("batch: need `PATH PROP VALUE`, got {line:?}").into());
                }
                let segs = parse_path(f[0])?;
                let path = tree.resolve(&segs)?;
                dev.set(&path, f[1], parse_value(f[2])?)?;
                n += 1;
            }
            println!("applied {n} writes");
            Ok(())
        }

        // Print what the device pushes. This is the library's subscription API
        // (`Streamer::poll`) with a human-readable renderer on top; a program
        // that wants to act on these events uses the library directly rather
        // than parsing this output.
        "watch" => {
            let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(30);
            let mut dev = Streamer::open_default()?;
            dev.sync()?;
            println!("watching for {secs}s …");
            // Say what this can and cannot see, so a silent window is not read
            // as "my other program's write did not land". The device pushes only
            // what it does for itself; a host write produces nothing at all.
            println!("(front-panel and firmware-derived changes only — the device");
            println!(" does not announce writes made by this or any other program)");
            let end = std::time::Instant::now() + Duration::from_secs(secs);
            while std::time::Instant::now() < end {
                match dev.poll(Duration::from_millis(500))? {
                    Some(Event::Property { path, prop, value }) => {
                        let p: Vec<String> = path.iter().map(|i| i.to_string()).collect();
                        println!("{} {} = {}", p.join("/"), prop, value.to_json());
                    }
                    Some(Event::FullState(n)) => {
                        println!("<full state: {} children>", n.children.len())
                    }
                    Some(Event::AddChild {
                        parent,
                        index,
                        node,
                    }) => {
                        let p: Vec<String> = parent.iter().map(|i| i.to_string()).collect();
                        println!(
                            "<add child {:?} at {}/{} — {} props, {} children>",
                            node.name,
                            p.join("/"),
                            index,
                            node.props.len(),
                            node.children.len()
                        );
                    }
                    Some(Event::Unknown { msg_type, body }) => {
                        println!(
                            "<unknown msg 0x{msg_type:02x}: {}>",
                            streamerx::vt::hex(&body[..body.len().min(32)])
                        )
                    }
                    None => {}
                }
            }
            Ok(())
        }

        // Everything the vendor app's Device Information panel shows.
        //
        // MEASURED: opening that panel sends NOTHING over USB - it is a view of
        // the tree the device pushed at HELLO. So is this.
        "info" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let i = streamerx::device_info(&tree);
            println!("Firmware Version:  {}", i.firmware);
            println!("Serial Number:     {}", i.serial);
            println!("Mixer Build:       {}", i.mixer_build);
            println!(
                "boardType:         {}",
                i.board_type
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| "-".into())
            );
            if !i.name.is_empty() {
                println!("systemName:        {}", i.name);
            }
            let (a, ia) = streamerx::brightness(&tree);
            println!(
                "buttons:           lit {}, unlit {}",
                a.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                ia.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            );
            println!("\nroot children:     {}", tree.children.len());
            let bad: Vec<String> = Node::EXPECTED_ROWS
                .iter()
                .filter_map(|(t, _)| {
                    tree.table_anomaly(t)
                        .map(|(f, w)| format!("{t} {f} rows, expected {w}"))
                })
                .collect();
            if bad.is_empty() {
                println!("tables:            all the expected width — rows are where they belong");
            } else {
                println!("tables:            !! {}", bad.join("; "));
                println!("                   row numbers are NOT trustworthy; power-cycle first");
            }
            Ok(())
        }

        // The Buttons slider on the app's Device Configuration page. Its two
        // thumbs are these two int32 properties on the single GUI node.
        //
        // MEASURED: the device stores whatever int you send - 300 and -1 both
        // read back unchanged - so the clamp below is ours, not the firmware's.
        "brightness" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let locate = |t: &Node| t.resolve(&parse_path("GUI{0}")?).map_err(|e| e.to_string());
            let level = |s: &str| parse_brightness(s).map(Value::Int);
            let rest: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
            match rest.as_slice() {
                [] => {
                    let (a, ia) = streamerx::brightness(&tree);
                    let show =
                        |v: Option<i32>| v.map(|v| v.to_string()).unwrap_or_else(|| "-".into());
                    println!(
                        "lit buttons   ({}) = {}",
                        streamerx::PROP_ACTIVE_BRIGHTNESS,
                        show(a)
                    );
                    println!(
                        "unlit buttons ({}) = {}",
                        streamerx::PROP_INACTIVE_BRIGHTNESS,
                        show(ia)
                    );
                    println!(
                        "\nrange 0..{}. A factory device holds {}/{}; the vendor app's own \
slider\nwill not go below {}, so anything under that is past what it can reach.",
                        streamerx::BRIGHTNESS_MAX,
                        streamerx::BRIGHTNESS_FACTORY.0,
                        streamerx::BRIGHTNESS_FACTORY.1,
                        streamerx::BRIGHTNESS_APP_MIN,
                    );
                    Ok(())
                }
                ["active", v] => write_verified(
                    &mut dev,
                    &tree,
                    &locate,
                    streamerx::PROP_ACTIVE_BRIGHTNESS,
                    level(v)?,
                ),
                ["inactive", v] => write_verified(
                    &mut dev,
                    &tree,
                    &locate,
                    streamerx::PROP_INACTIVE_BRIGHTNESS,
                    level(v)?,
                ),
                [a, ia] => {
                    let (av, iav) = (level(a)?, level(ia)?);
                    write_verified(
                        &mut dev,
                        &tree,
                        &locate,
                        streamerx::PROP_ACTIVE_BRIGHTNESS,
                        av,
                    )?;
                    let fresh = dev.sync()?;
                    write_verified(
                        &mut dev,
                        &fresh,
                        &locate,
                        streamerx::PROP_INACTIVE_BRIGHTNESS,
                        iav,
                    )
                }
                _ => Err("brightness takes nothing, `active N`, `inactive N`, \
or two numbers ACTIVE INACTIVE"
                    .into()),
            }
        }

        // Factory reset, exactly as the app does it.
        //
        // CAPTURED: the app's Reset Device button, after its own confirmation
        // dialog, sends ONE message - `updateResetDeviceRequested = true` on
        // SYSTEM - and nothing else. The device then drops off the USB bus,
        // comes back with a new device address, and clears the flag itself.
        //
        // MEASURED from the capture, on firmware 1.2.1: the device never
        // replies to the write at all. It keeps streaming USB audio on its old
        // address for ~9.7 s, is off the bus for ~15.4 s, and its NEW device
        // address appears ~25.0 s after the write. The tree
        // comes back with 221 root children, the narrowest ever seen here; the
        // serial number, the firmware version and boardType survive.
        "reset" => {
            let confirmed = args.iter().any(|a| a == "--yes");
            if !confirmed {
                // Written with one eprintln per line on purpose: a `\n\`
                // continuation in a Rust string swallows the next line's
                // leading whitespace, which silently flattens the indentation
                // of anything meant to look like a list or a command.
                eprintln!("streamerx reset — FACTORY RESET");
                eprintln!();
                eprintln!(
                    "The vendor app words it: \"This will clear all mixer settings, SMART Pads"
                );
                eprintln!("and unit configurations.\" MEASURED, it also restores the button");
                eprintln!(
                    "brightness, the preamp gain and mode, and the whole channel DSP to factory"
                );
                eprintln!("values. The serial number, the firmware version and boardType survive.");
                eprintln!();
                eprintln!("The device reboots and re-enumerates, so:");
                eprintln!(
                    "  * its /dev/hidraw node moves — never hard-code one, use `streamerx list`"
                );
                eprintln!(
                    "  * anything holding a session — `streamerx watch`, a program using the"
                );
                eprintln!("    library — is left with a dead handle and must reopen the device");
                eprintln!(
                    "  * MEASURED: it never replies; ~10 s of audio, ~15 s dark, back after ~25 s"
                );
                eprintln!();
                eprintln!("Save the state you want back FIRST — `dump` is the only record of it:");
                eprintln!();
                eprintln!("    streamerx dump > before.json");
                eprintln!("    streamerx reset --yes");
                eprintln!(
                    "    # ... the device is off the bus ~15 s, back ~25 s after the write ..."
                );
                eprintln!("    # then diff before.json against a fresh dump and replay the");
                eprintln!("    # differences with `streamerx batch` (docs/hazards.md).");
                eprintln!();
                eprintln!(
                    "Restore in the order mode -> processing -> gain: `instrument on` drives"
                );
                eprintln!("through the other mode, and that resets BOTH remembered preamp gains.");
                eprintln!();
                eprintln!("Re-run with --yes to go ahead.");
                return Err("refused: no --yes".into());
            }
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let path = tree.resolve(&parse_path("SYSTEM{0}")?)?;
            println!("resetting — the device will reboot and re-enumerate");
            dev.set(&path, streamerx::PROP_RESET_DEVICE, Value::Bool(true))?;
            println!(
                "sent {} = true\n\n\
There is no read-back to do: the device leaves the bus. Wait for it, then\n\
`streamerx list` to find where it came back.",
                streamerx::PROP_RESET_DEVICE
            );
            Ok(())
        }

        // The channel DSP: the two mode toggles, the VoxLab dials, and a
        // readout of the whole chain, for any of the three processed inputs.
        "dsp" | "voxlab" | "processing" | "advanced" => {
            // Which of the three processed inputs, and what is left of the
            // arguments once its name has been taken off the front. Pure, so it
            // and the dial parse below happen before the device is touched.
            let (input, a) = split_input(&args);
            let dials = if cmd == "voxlab" {
                parse_dials(a)?
            } else {
                None
            };

            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let locate = |t: &Node| row_by_property(t, "CHANNEL", "channelInputSource", input);
            let path = locate(&tree)?;
            let n = tree.child(&path).ok_or("no CHANNEL row for that input")?;
            let row = tree
                .table("CHANNEL")
                .iter()
                .position(|&i| i == path[0])
                .unwrap_or(0);
            let who = format!("CHANNEL{{{row}}} — {}", input_name(input));
            let getf = |k: &str| match n.get(k) {
                Some(Value::Double(d)) => *d,
                _ => f64::NAN,
            };
            let getb = |k: &str| matches!(n.get(k), Some(Value::Bool(true)));
            let advanced = getb("channelAdvancedProcessing");
            let bypassed = getb("channelBypassProcessing");

            match cmd {
                "processing" => match a.first().map(|s| s.as_str()) {
                    None => {
                        println!(
                            "{who}  processing: {} (channelBypassProcessing = {bypassed})",
                            if bypassed {
                                "OFF — effects bypassed"
                            } else {
                                "on"
                            }
                        );
                        Ok(())
                    }
                    Some(v) => {
                        let on = on_off(v)?;
                        // The app's green/red circle is the INVERSE of this field.
                        write_verified(
                            &mut dev,
                            &tree,
                            &locate,
                            "channelBypassProcessing",
                            Value::Bool(!on),
                        )
                    }
                },
                "advanced" => match a.first().map(|s| s.as_str()) {
                    None => {
                        println!(
                            "{who}  advanced: {}",
                            if advanced {
                                "on — the ten parameters are edited directly, the dials are inert"
                            } else {
                                "off — VoxLab: the device derives the parameters from the three dials"
                            }
                        );
                        Ok(())
                    }
                    Some(v) => {
                        let on = on_off(v)?;
                        if !on && advanced {
                            eprintln!("warning: turning Advanced OFF makes the device RESET the derived\n         parameters, exactly as the vendor app warns. Save them first if\n         you want them back: streamerx get 'CHANNEL{{{row}}}'");
                        }
                        write_verified(
                            &mut dev,
                            &tree,
                            &locate,
                            "channelAdvancedProcessing",
                            Value::Bool(on),
                        )
                    }
                },
                "voxlab" => {
                    let Some(vals) = dials else {
                        let (d, sp, pu) = (
                            getf("channelDepth"),
                            getf("channelSparkle"),
                            getf("channelPunch"),
                        );
                        println!("{who}");
                        println!("depth {d:.3}  sparkle {sp:.3}  punch {pu:.3}   (advanced = {advanced})");
                        if advanced {
                            println!("\nAdvanced is ON, so these dials are INERT — the device does not\nexpand them. `streamerx advanced off` to use them (it resets the\nderived parameters).");
                        }
                        // The device's own dials, so unlike the command line
                        // they can be unreadable: say which, rather than
                        // printing a column of NaN — and rather than asserting
                        // something about the hardware that was never
                        // established. `getf` cannot tell "absent" from
                        // "present but not a Double", and both arrive here as
                        // NaN, so neither may be reported as an out-of-range
                        // dial.
                        let missing: Vec<&str> = streamerx::voxlab::DIALS
                            .iter()
                            .filter(|(_, prop)| !matches!(n.get(prop), Some(Value::Double(_))))
                            .map(|(name, _)| *name)
                            .collect();
                        match streamerx::voxlab::expand(d, sp, pu) {
                            Some(implied) => {
                                println!("\nwhat these dials imply:");
                                for (k, v) in implied {
                                    println!("   {k:22} {v:.6}   device has {:.6}", getf(k));
                                }
                            }
                            None if !missing.is_empty() => println!(
                                "\nthis row has no readable {} — the property is absent or is not\n\
                                 a double, so there is nothing to expand from.",
                                missing.join(" or ")
                            ),
                            None => println!(
                                "\nthe device is holding a dial outside 0..1, so there is nothing\n\
                                 to imply from it — the expansion is undefined there."
                            ),
                        }
                        return Ok(());
                    };
                    if advanced {
                        return Err("Advanced is on, so the dials do nothing.\n       Run `streamerx advanced off` first — note it resets the derived parameters.".into());
                    }
                    for ((_, prop), v) in streamerx::voxlab::DIALS.iter().zip(vals) {
                        dev.set(&path, prop, Value::Double(v))?;
                    }
                    std::thread::sleep(Duration::from_millis(700));
                    let fresh = dev.sync()?;
                    let m = fresh
                        .child(&locate(&fresh)?)
                        .ok_or("no CHANNEL row for that input")?;
                    println!(
                        "{who}: depth {} sparkle {} punch {} — the device derived:",
                        vals[0], vals[1], vals[2]
                    );
                    let mut worst: f64 = 0.0;
                    // `parse_dials` already refused anything outside 0..1, so
                    // the expansion cannot be None here.
                    let implied = streamerx::voxlab::expand(vals[0], vals[1], vals[2])
                        .ok_or("dial out of range")?;
                    for (k, want) in implied {
                        let got = match m.get(k) {
                            Some(Value::Double(d)) => *d,
                            _ => f64::NAN,
                        };
                        worst = worst.max((got - want).abs());
                        println!("   {k:22} {got:.6}   (predicted {want:.6})");
                    }
                    println!("worst deviation from the model: {worst:.2e}");
                    Ok(())
                }
                _ => {
                    println!("{who} — one of the three processed inputs\n");
                    println!(
                        "  processing : {}",
                        if bypassed { "OFF (bypassed)" } else { "on" }
                    );
                    println!(
                        "  advanced   : {}",
                        if advanced { "on" } else { "off (VoxLab)" }
                    );
                    println!(
                        "  voxlab     : depth {:.3}  sparkle {:.3}  punch {:.3}",
                        getf("channelDepth"),
                        getf("channelSparkle"),
                        getf("channelPunch")
                    );
                    // The schema and the unit curves both live in the library,
                    // so this loop is only formatting. `dsp::show` renders the
                    // real unit beside the stored 0..1 for every parameter that
                    // has a calibrated curve; the on/off switches and the three
                    // Q values (which the vendor app cannot reach, so nothing
                    // ever displayed them) simply have none.
                    for (title, keys) in streamerx::dsp::CHAIN {
                        println!("\n  {title}");
                        for k in *keys {
                            let v = n.get(k).cloned();
                            let real = match v {
                                Some(Value::Double(d)) => streamerx::dsp::show(k, d)
                                    .map(|s| format!("   = {s}"))
                                    .unwrap_or_default(),
                                _ => String::new(),
                            };
                            println!("     {k:22} {}{real}", shown(&v));
                        }
                    }
                    Ok(())
                }
            }
        }

        // The front-panel mic mute, driven the way the button drives it.
        //
        // MEASURED: writing `mutePressed` on the three mic-side SOLOMUTEBUTTONs
        // is a momentary press that TOGGLES the mute, audio included - the USB
        // capture goes to exact digital zero and back. Never write
        // `emergencyMuteActive` directly: it sets the flag without moving the
        // mute, and on 2026-08-20 doing so left the device's mute logic
        // INVERTED - red LED passing audio, green LED silent - until a power
        // cycle. It is a status mirror, not a control.
        "micmute" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let muted = streamerx::emergency_mute(&tree).ok_or("no EMERGENCYMUTE")?;
            let want = match args.get(1).map(|s| s.as_str()) {
                None => {
                    println!(
                        "mic mute: {} (emergencyMuteActive = {muted})",
                        if muted {
                            "ON — button red, mic silent"
                        } else {
                            "off — button green"
                        }
                    );
                    return Ok(());
                }
                Some("toggle") => !muted,
                Some(v) => on_off(v).map_err(|_| "micmute takes on, off or toggle")?,
            };
            if want == muted {
                println!("already {}", if muted { "muted" } else { "unmuted" });
                return Ok(());
            }
            // A real button press sets all three at once; replicate that.
            for path in streamerx::mic_mute_paths(&tree)? {
                dev.set(&path, streamerx::PROP_MUTE_PRESSED, Value::Bool(true))?;
            }
            std::thread::sleep(Duration::from_millis(600));
            // Re-resolve against the fresh tree rather than reusing the row we
            // read above: a sync can come back with a different layout, and
            // checking a new tree at an old index is how a read-back lies.
            let fresh = dev.sync()?;
            let now = streamerx::emergency_mute(&fresh).ok_or("no EMERGENCYMUTE")?;
            println!("mic mute: {} -> {}", muted, now);
            if now != want {
                return Err(
                    "the press did not take. Either the device is out of sync, or its \
control task is wedged — check\n       whether the front panel responds at all. A wedged device \
still answers reads normally,\n       so this command cannot tell them apart. Power-cycle either \
way; docs/hazards.md."
                        .into(),
                );
            }
            Ok(())
        }

        // The combo-jack input's preamp: level, mic/instrument, phantom power.
        //
        // CAPTURED from the vendor app's channel-settings panel. The host writes
        // `inputMicrophoneType` (3 mic, 1 instrument); the device DERIVES
        // `inputType` (0 mic, 1 instrument) and pushes it back, so `inputType`
        // is a readout, not a control.
        "gain" | "instrument" | "phantom" => {
            // MEASURED 2026-08-22: each processed input has its own preamp row,
            // and the app's Level control writes that row's own gain — the
            // headset panel moved `INPUTSOURCE{1}.inputMicrophoneGain` 20 -> 23
            // while the mic panel moved `INPUTSOURCE{0}.inputInstrumentGain`.
            let (input, a) = split_input(&args);
            if input != 0 && cmd != "gain" {
                return Err(format!(
                    "`{cmd}` is a combo-jack control: only the mic input has a mic/instrument \
level switch\n       and phantom power. The app offers neither on the {} panel.",
                    input_name(input)
                )
                .into());
            }
            // Everything above depends only on argv, and so does the gain
            // itself: settle it before paying for a session and a full tree
            // sync. See `parse_dials` for why a wasted session is not just slow.
            let want_db = match (cmd, a.first()) {
                ("gain", Some(v)) => Some(parse_gain_db(v)?),
                _ => None,
            };

            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let locate = |t: &Node| row_by_property(t, "INPUTSOURCE", "inputId", input);
            let path = locate(&tree)?;
            let node = tree
                .child(&path)
                .ok_or("no INPUTSOURCE row for that input")?;
            let instrument = matches!(node.get("inputMicrophoneType"), Some(Value::Int(1)));
            // Which gain field the panel's Level control edits depends on the mode.
            let gain_prop = if instrument {
                "inputInstrumentGain"
            } else {
                "inputMicrophoneGain"
            };

            // `want_db` carries the already-parsed, already-range-checked gain,
            // so the write arm below never re-derives it from `a`.
            match (cmd, want_db, a.first().map(|s| s.as_str())) {
                ("gain", _, None) => {
                    println!(
                        "{}: {gain_prop} = {} dB  ({} mode)",
                        input_name(input),
                        shown(&node.get(gain_prop).cloned()),
                        if instrument { "instrument" } else { "mic" }
                    );
                    if input == 2 {
                        println!(
                            "note: with no transmitter paired the app shows no Level control \
here at all —\n      it offers `Pair New Device` instead. Whether this field is the one a \
paired\n      transmitter uses is UNVERIFIED; nothing was paired when it was mapped."
                        );
                    }
                    Ok(())
                }
                // Matching on the value parsed above, not on `a` again: the two
                // cannot then drift into a state where a valid `gain 24` is
                // rejected by a branch that only exists to unwrap an Option.
                ("gain", Some(db), _) => {
                    write_verified(&mut dev, &tree, &locate, gain_prop, Value::Int(db))
                }
                ("instrument", _, None) => {
                    println!(
                        "instrument mode: {}  (inputMicrophoneType = {}, inputType = {})",
                        if instrument { "on" } else { "off" },
                        shown(&node.get("inputMicrophoneType").cloned()),
                        shown(&node.get("inputType").cloned())
                    );
                    Ok(())
                }
                ("instrument", _, Some(v)) => {
                    let on = on_off(v)?;
                    let want = Value::Int(if on { 1 } else { 3 });
                    // MEASURED: a mode change makes the device restore its own
                    // remembered gain for that mode, discarding whatever was set
                    // before. Set the mode first, then the gain - never the
                    // other way round.
                    // MEASURED 2026-08-21, isolated by a tree diff either side
                    // of one mode toggle: the ONLY other property that moved was
                    // CHANNEL{0}.channelBypassProcessing, false -> true. A mode
                    // change bypasses the mic channel's whole effects chain.
                    eprintln!(
                        "note: a mode change has two side effects on the device.\n\
      * it restores the device's remembered gain for the new mode, so set\n\
        `streamerx gain` AFTERWARDS, not before\n\
      * it BYPASSES the mic channel's processing — re-enable with\n\
        `streamerx processing on`"
                    );

                    // MEASURED, twice (2026-08-20 and again after a power cycle
                    // on 2026-08-21): after a power cycle the tree keeps its
                    // pre-boot mode while the HARDWARE boots to mic, and both
                    // `inputMicrophoneType` and the device-derived `inputType`
                    // read the stale value. Writing the value the field already
                    // holds is a no-op, so the naive `instrument on` reports
                    // success and leaves the ring pink. Drive it through the
                    // other state instead - a real change does move the
                    // hardware. Costs one extra write only in the case where
                    // the tree cannot be trusted anyway.
                    if node.get("inputMicrophoneType") == Some(&want) {
                        eprintln!(
                            "note: the tree already reads {}, which after a power cycle \
means nothing -\n      it keeps the pre-boot value while the hardware boots to mic. Driving \
through\n      the other state to force it. Check the ring: PINK is mic, BLUE is \
instrument.\n      (Cyan is wireless and green is headset — do not read those as blue.)",
                            if on { "instrument" } else { "mic" }
                        );
                        let other = Value::Int(if on { 3 } else { 1 });
                        dev.set(&path, "inputMicrophoneType", other)?;
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    write_verified(&mut dev, &tree, &locate, "inputMicrophoneType", want)
                }
                ("phantom", _, None) => {
                    println!(
                        "P48 phantom power: {}",
                        match node.get("inputPower") {
                            Some(Value::Int(1)) => "ON",
                            _ => "off",
                        }
                    );
                    Ok(())
                }
                ("phantom", _, Some(v)) => {
                    let on = on_off(v)?;
                    if on {
                        eprintln!(
                            "warning: P48 sends 48 V down the XLR pins. Safe for condenser \
mics,\n         but it can damage some ribbon mics and unbalanced sources. \
Unplug first\n         if you are unsure."
                        );
                        // DOCUMENTED by RØDE: the device mutes the combo jack
                        // for 3 s after this, to suppress the click. Anything
                        // measured inside that window reads as a dead input.
                        eprintln!("note:    the combo jack is muted for ~3 s while P48 comes up.");
                    }
                    write_verified(
                        &mut dev,
                        &tree,
                        &locate,
                        "inputPower",
                        Value::Int(if on { 1 } else { 0 }),
                    )
                }
                _ => unreachable!(),
            }
        }

        // Apply an audio configuration profile the way the vendor app does.
        "profile" => {
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let Some(name) = args.get(1) else {
                let cur = tree
                    .table(streamerx::TYPE_AUDIO)
                    .first()
                    .and_then(|&i| tree.children.get(i))
                    .and_then(|n| n.get("activeStreamerXMixPreset"))
                    .cloned();
                println!("activeStreamerXMixPreset = {}", shown(&cur));
                println!(
                    "\nprofiles: {}",
                    streamerx::PROFILES
                        .iter()
                        .map(|(n, _, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                // One line per println: an embedded "\n   …" inside a single
                // string carries the *source* indentation into the output, which
                // is what this used to do — the continuation lines came out
                // indented 26 columns under a left-aligned first line.
                println!("\nThe device does NOT apply a profile itself: setting");
                println!("`activeStreamerXMixPreset` alone changes nothing audible.");
                println!("These write the individual levels, the way the app does.");
                println!();
                println!("`custom` is the mix you saved in the app. It lives there,");
                println!("not on the device, so it cannot be applied from here.");
                return Ok(());
            };
            let name = name.to_lowercase();
            let Some((_, id, strips)) = streamerx::PROFILES.iter().find(|(n, _, _)| *n == name)
            else {
                return Err(format!(
                    "unknown profile {name:?}; try one of: {}",
                    streamerx::PROFILES
                        .iter()
                        .map(|(n, _, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .into());
            };
            for ps in strips.iter() {
                let mpath = monitor_path(&tree, ps.input_id)?;
                let channel = streamerx::strips(&tree)
                    .into_iter()
                    .find(|s| s.is_live() && s.input_id == ps.input_id)
                    .map(|s| s.channel)
                    .ok_or_else(|| format!("input {} is not a live strip", ps.input_id))?;
                let spath = stream_path(&tree, channel)?;
                dev.set(&mpath, "mixLink", Value::Bool(ps.link))?;
                dev.set(&spath, PROP_STREAM_LEVEL, Value::Double(ps.stream))?;
                dev.set(
                    &mpath,
                    PROP_MONITOR_LEVEL,
                    Value::Str(ps.monitor.to_string()),
                )?;
                println!(
                    "  {:<15} link {:<5} stream {:<5} monitor {}",
                    input_label(ps.input_id),
                    ps.link,
                    ps.stream,
                    ps.monitor
                );
                // The loopback fix IS a zeroed stream send on USB 1, and this
                // loop writes every strip's stream send — so `streaming` and
                // `presentation` silently switch the hardware loopback back on.
                // Warn where the write happens: a user who applied the fix last
                // week is otherwise recording their own desktop audio with
                // nothing on screen to say so.
                if ps.input_id == streamerx::HOST_INPUT_ID && ps.stream > 0.0 {
                    eprintln!(
                        "  ^^ this re-enables the HARDWARE LOOPBACK — the desktop audio is back\n     \
in the capture stream. `streamerx stream {} 0.0` to kill it again.",
                        channel
                    );
                }
            }
            let apath = tree
                .table(streamerx::TYPE_AUDIO)
                .first()
                .copied()
                .ok_or("no AUDIO node")?;
            dev.set(&[apath], "activeStreamerXMixPreset", Value::Int(*id))?;
            println!("activeStreamerXMixPreset = {id} ({name})");
            Ok(())
        }

        // Monitor-only mute. MEASURED: silences the headphones, leaves the
        // stream untouched - and like the monitor fader it needs an unlinked row.
        "mute" => {
            let input_id: i32 = args
                .get(1)
                .ok_or("mute needs an INPUTID (see `streamerx mixer`)")?
                .parse()
                .map_err(|_| "INPUTID must be a number")?;
            let locate = move |t: &Node| monitor_path(t, input_id).map_err(|e| e.to_string());
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let path = locate(&tree)?;
            match args.get(2).map(|s| s.as_str()) {
                None => {
                    let v = tree.child(&path).and_then(|n| n.get("mixMute")).cloned();
                    println!(
                        "input {input_id} ({}) mixMute = {} (monitor only)",
                        input_label(input_id),
                        shown(&v)
                    );
                    Ok(())
                }
                Some(v) => {
                    let on = on_off(v)?;
                    if tree
                        .child(&path)
                        .and_then(|n| n.get("mixLink"))
                        .map(|v| matches!(v, Value::Bool(true)))
                        .unwrap_or(false)
                    {
                        return Err(format!(
                            "input {input_id} is LINKED, so the device ignores this MIX cell.\n       Unlink first:  streamerx link {input_id} off"
                        )
                        .into());
                    }
                    write_verified(&mut dev, &tree, &locate, "mixMute", Value::Bool(on))
                }
            }
        }

        // The link is what decides whether the monitor fader exists at all.
        "link" => {
            let input_id: i32 = args
                .get(1)
                .ok_or("link needs an INPUTID (see `streamerx mixer`)")?
                .parse()
                .map_err(|_| "INPUTID must be a number")?;
            let locate = move |t: &Node| monitor_path(t, input_id).map_err(|e| e.to_string());
            let mut dev = open_device()?;
            let tree = dev.sync()?;
            let path = locate(&tree)?;
            match args.get(2).map(|s| s.as_str()) {
                None => {
                    let v = tree.child(&path).and_then(|n| n.get("mixLink")).cloned();
                    let linked = matches!(v, Some(Value::Bool(true)));
                    println!(
                        "input {input_id} ({}) mixLink = {}",
                        input_label(input_id),
                        shown(&v)
                    );
                    println!(
                        "{}",
                        if linked {
                            "LINKED - stream and monitor move together; the monitor fader is ignored"
                        } else {
                            "unlinked - the monitor fader is live and independent of the stream send"
                        }
                    );
                    Ok(())
                }
                Some(v) => {
                    let on = on_off(v)?;
                    write_verified(&mut dev, &tree, &locate, "mixLink", Value::Bool(on))
                }
            }
        }

        other => Err(format!("unknown command {other:?}\n\n{USAGE}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    /// The dial parse is argv-only on purpose — it runs before the device is
    /// opened, so a typo costs neither a HELLO nor a tree sync — which also
    /// makes it the one part of the voxlab arm that can be tested without
    /// hardware.
    #[test]
    fn parse_dials_validates_before_the_device_is_touched() {
        assert_eq!(parse_dials(&argv(&[])).unwrap(), None, "the read-out form");
        assert_eq!(
            parse_dials(&argv(&["0.75", "0.8", "0.7"])).unwrap(),
            Some([0.75, 0.8, 0.7])
        );
        // `parse_unit` trims, so the dials accept what the faders already do.
        assert_eq!(
            parse_dials(&argv(&[" 0.6", "0.6 ", "0.6"])).unwrap(),
            Some([0.6, 0.6, 0.6])
        );

        // Wrong arity is reported as arity, not as a bad number.
        for wrong in [vec!["0.5"], vec!["0.5", "0.5"], vec!["0.5"; 4]] {
            let e = parse_dials(&argv(&wrong)).unwrap_err();
            assert!(e.contains("three numbers"), "{wrong:?} -> {e}");
        }

        // Out of range names the dial that was wrong, by position.
        for (i, name) in ["depth", "sparkle", "punch"].iter().enumerate() {
            let mut a = vec!["0.5", "0.5", "0.5"];
            a[i] = "2.0";
            let e = parse_dials(&argv(&a)).unwrap_err();
            assert!(e.starts_with(name), "expected {name} to be named, got {e}");
            assert!(e.contains("outside 0..1"), "{e}");
        }
        assert!(parse_dials(&argv(&["-0.5", "0.5", "0.5"]))
            .unwrap_err()
            .starts_with("depth"));
        assert!(parse_dials(&argv(&["x", "0.5", "0.5"]))
            .unwrap_err()
            .contains("not a number"));
    }

    /// Every command that can reject an argument from argv does so, and no
    /// valid invocation is rejected.
    ///
    /// This test is the reason `preflight` is one pure function instead of a
    /// guard in each match arm: the arms cannot be exercised without a device,
    /// so the property "a typo never opens a session" was previously asserted
    /// only by prose — and had already drifted to two commands out of eleven.
    #[test]
    fn preflight_rejects_bad_argv_for_every_command() {
        let bad: &[(&[&str], &str)] = &[
            (&["get"], "needs a PATH"),
            (&["set", "MIX{0}"], "needs a PROP"),
            (&["set", "MIX{0}", "mixMute"], "needs a VALUE"),
            (&["monitor"], "INPUTID"),
            (&["monitor", "x"], "must be a number"),
            (&["monitor", "7", "2.0"], "outside 0..1"),
            (&["monitor", "7", "x"], "not a number"),
            (&["mute"], "INPUTID"),
            (&["mute", "0", "maybe"], "expected `on` or `off`"),
            (&["link", "0", "maybe"], "expected `on` or `off`"),
            (&["stream"], "CHANNEL"),
            (&["stream", "x"], "must be a number"),
            (&["stream", "4", "9"], "outside 0..1"),
            (&["watch", "abc"], "not a number of seconds"),
            (&["brightness", "999", "8"], "outside 0..255"),
            (&["brightness", "-1"], "outside 0..255"),
            (&["brightness", "active"], "needs a level"),
            (&["brightness", "active", "300"], "outside 0..255"),
            (&["micmute", "maybe"], "on, off or toggle"),
            (&["profile", "bogus"], "unknown profile"),
            (&["processing", "maybe"], "expected `on` or `off`"),
            (&["advanced", "maybe"], "expected `on` or `off`"),
            (&["voxlab", "2", "0.5", "0.5"], "outside 0..1"),
            (&["voxlab", "0.5", "0.5"], "three numbers"),
            (&["gain", "100"], "outside 0..76"),
            (&["gain", "x"], "whole number of dB"),
            (&["instrument", "maybe"], "expected `on` or `off`"),
            (&["phantom", "maybe"], "expected `on` or `off`"),
            // Combo-jack-only commands, decidable without the tree.
            (&["instrument", "headset", "on"], "combo-jack control"),
            (&["phantom", "wireless", "on"], "combo-jack control"),
        ];
        for (a, want) in bad {
            let v = argv(a);
            let e = match preflight(a[0], &v) {
                Err(e) => e,
                Ok(()) => panic!("{a:?} should have been rejected"),
            };
            assert!(e.contains(want), "{a:?}: expected {want:?}, got {e:?}");
        }

        // ...and nothing valid is turned away. These are all read or write
        // forms the CLI accepts; preflight must be transparent to them.
        for a in [
            vec!["list"],
            vec!["dump"],
            vec!["map"],
            vec!["mixer"],
            vec!["info"],
            vec!["batch"],
            vec!["reset"],
            vec!["reset", "--yes"],
            vec!["get", "CHANNEL{0}"],
            vec!["get", "CHANNEL{0}", "hpfOn"],
            vec!["set", "MIX{0}", "mixMute", "b:true"],
            vec!["monitor", "7"],
            vec!["monitor", "7", "0.5"],
            vec!["stream", "4", "0.0"],
            vec!["mute", "0", "on"],
            vec!["link", "0", "off"],
            vec!["watch"],
            vec!["watch", "60"],
            vec!["brightness"],
            vec!["brightness", "255", "8"],
            vec!["brightness", "active", "200"],
            vec!["micmute"],
            vec!["micmute", "toggle"],
            vec!["profile"],
            vec!["profile", "streaming"],
            vec!["dsp"],
            vec!["dsp", "wireless"],
            vec!["processing", "on"],
            vec!["advanced", "headset", "off"],
            vec!["voxlab"],
            vec!["voxlab", "0.75", "0.8", "0.7"],
            vec!["voxlab", "headset", "0.6", "0.6", "0.6"],
            vec!["gain"],
            vec!["gain", "24"],
            vec!["gain", "headset", "30"],
            vec!["instrument", "on"],
            vec!["phantom", "off"],
        ] {
            let v = argv(&a);
            assert!(
                preflight(a[0], &v).is_ok(),
                "{a:?} is valid but preflight rejected it: {:?}",
                preflight(a[0], &v).unwrap_err()
            );
        }
    }

    /// A root whose children are just typed placeholders, run-length encoded.
    fn root(layout: &[(&str, usize)]) -> Node {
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

    /// The shape a real table has: one node, a gap of other children, then the
    /// rest. Both runs belong to the table, so both have to show.
    #[test]
    fn table_span_shows_every_run_a_table_is_split_across() {
        let t = root(&[("MIX", 1), ("OTHER", 3), ("MIX", 4)]);
        assert_eq!(
            table_span(&t, "MIX"),
            "MIX 5 rows: 0, 4..7 !! 5 rows, a power-cycled device has 120"
        );
        assert_eq!(table_span(&t, "OTHER"), "OTHER 3 rows: 1..3");
        assert_eq!(table_span(&t, "NOSUCHTYPE"), "NOSUCHTYPE <none>");
    }

    /// A power-cycled device's counts draw no warning; a mutated one does.
    #[test]
    fn table_span_flags_only_a_wrong_row_count() {
        let ok = root(&[("CHANNEL", 10)]);
        assert_eq!(table_span(&ok, TYPE_CHANNEL), "CHANNEL 10 rows: 0..9");

        let grown = root(&[("CHANNEL", 11)]);
        assert_eq!(
            table_span(&grown, TYPE_CHANNEL),
            "CHANNEL 11 rows: 0..10 !! 11 rows, a power-cycled device has 10"
        );
    }

    /// The endpoint-polling warning is suppressed only by the quirk that
    /// actually polls. Matching the device id alone — which this did — treats
    /// any unrelated quirk on 19f7:0038 as protection and silently drops the
    /// one warning that stands between the operator and a wedged panel.
    #[test]
    fn only_the_always_poll_bit_counts_as_protection() {
        let yes = "0x19f7:0x0038:0x400,(null),(null),(null)";
        assert!(quirks_list_polls_streamer_x(yes));
        // Real kernels print it uppercase too, and with other devices alongside.
        assert!(quirks_list_polls_streamer_x(
            "0x046D:0xC52B:0x8,0x19F7:0x0038:0x410"
        ));
        // The kernel's own sscanf("0x%hx:0x%hx:0x%x") accepts unpadded ids, so
        // this is a WORKING quirk and must not read as absent.
        assert!(quirks_list_polls_streamer_x("0x19f7:0x38:0x400"));

        // Some other quirk on the same device is NOT ALWAYS_POLL.
        assert!(!quirks_list_polls_streamer_x("0x19f7:0x0038:0x8"));
        // The right quirk on some other device does not cover ours.
        assert!(!quirks_list_polls_streamer_x("0x19f7:0x0051:0x400"));
        assert!(!quirks_list_polls_streamer_x("(null),(null)"));
        assert!(!quirks_list_polls_streamer_x(""));
    }

    /// The input selector takes the three NAMES and nothing else. A bare digit
    /// must stay an argument: `streamerx gain 0` means "set the mic gain to
    /// 0 dB", and reading it as "input 0" would silently turn a write into a
    /// read.
    #[test]
    fn an_input_selector_is_a_name_never_a_number() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        let a = argv(&["gain", "headset", "24"]);
        assert_eq!(split_input(&a), (1, &a[2..]));

        let a = argv(&["gain", "0"]);
        assert_eq!(split_input(&a), (0, &a[1..]));

        let a = argv(&["voxlab", "0.75", "0.8", "0.7"]);
        assert_eq!(split_input(&a), (0, &a[1..]));

        let a = argv(&["dsp"]);
        assert_eq!(split_input(&a), (0, &a[1..]));

        assert_eq!(parse_input("wireless"), Some(2));
        assert_eq!(parse_input("2"), None);
        assert_eq!(input_name(1), "headset");
    }

    /// A table row is found by the identity the row carries, not by its
    /// ordinal: `CHANNEL.channelInputSource` and `INPUTSOURCE.inputId`.
    #[test]
    fn a_row_is_found_by_the_identity_it_carries() {
        let mut t = root(&[("CHANNEL", 3)]);
        // Deliberately out of order, so an ordinal lookup would get it wrong.
        for (i, src) in [2i32, 0, 1].into_iter().enumerate() {
            t.children[i]
                .props
                .push(("channelInputSource".into(), Value::Int(src)));
        }
        assert_eq!(
            row_by_property(&t, "CHANNEL", "channelInputSource", 0),
            Ok(vec![1])
        );
        assert_eq!(
            row_by_property(&t, "CHANNEL", "channelInputSource", 2),
            Ok(vec![0])
        );
        assert!(row_by_property(&t, "CHANNEL", "channelInputSource", 7).is_err());
    }
}
