# streamerx

Control for the RØDE Streamer X: a web GUI that runs on any operating system, a
Linux CLI, and the zero-dependency Rust library both are built on.

The device has no Linux software. Its vendor HID protocol has been reverse
engineered and is documented here in full, so this crate is one implementation
of a spec you can reimplement in any language — see
[docs/protocol.md](docs/protocol.md).

> Unofficial, and unaffiliated with RØDE. Nothing here comes from vendor
> documentation or vendor support — it was worked out by watching one device's
> own USB traffic. It talks directly to your hardware and you use it at your own
> risk. See [Disclaimer](#disclaimer).

## Web GUI

[![The web GUI: mix presets, the mixer with per-strip stream and monitor faders,
and the Advanced processing pages with measured response
curves](docs/images/web-gui.png)](docs/images/web-gui.png)

One self-contained HTML file. No server, no install, no external requests, and
it works on Windows, macOS and Linux alike — WebHID belongs to the browser, not
to the operating system.

Three ways to run it, all the same page:

- Open it hosted: <https://kovalev-org.github.io/streamerx/>
- Download `streamerx-web-*.html` from a
  [release](https://github.com/kovalev-org/streamerx/releases) and open the file
- Build it: `./web/build.sh`, which writes `web/dist/streamerx.html`

Then click Connect and pick the device.

It gives you the mixer, the input-source selector, preamp gain with the
mic/instrument and P48 toggles, the three VoxLab macros, all seven Advanced
processing pages, the mix presets, button brightness and a factory reset.

It shows the device rather than its own idea of it. Change something from the
CLI, the vendor application or the front panel and the page follows within a
couple of seconds — the device notifies nobody of a write, so the page re-reads
on a timer rather than assuming it is the only thing writing.

The protocol codec is this crate's own Rust — the ValueTree parser, `TYPE{n}`
addressing, the DSP curves, the VoxLab expansion and the measured fader taper —
compiled to WebAssembly and inlined into the page. The browser and the CLI share
one implementation rather than two that can disagree.

Every curve it draws is measured behaviour, not a guess from a parameter name.
The compressor's shaded region is its real gain reduction and stops growing at
the measured 12.6 dB clamp; the high-pass slope is the measured 24 dB/octave
rather than the 12 the vendor app prints; the EQ bell widths come from a
measured Q table.

### What it requires

| | |
|---|---|
| Browser | Chromium-based, on the desktop: Chrome, Edge, Brave or Opera, version 89 or newer. |
| Not supported | Firefox and Safari do not implement WebHID and have both declined to. No browser on iOS can run it, because they are all WebKit. Chrome on Android does not have WebHID either. |
| Operating system | Any. Verified on Linux and on Windows 11 (Edge, opened from `file://`). macOS is untested here, but nothing in the page is platform-specific. |
| Context | A secure context — which `file://` is, so a downloaded page just opens. `https://` and `http://localhost` also work. Plain `http://` from another host does not. |
| Linux only | The udev rule and the `usbhid` quirk, both below. Neither is optional. On Windows and macOS there is nothing to install: their HID stacks grant access on the user's approval and poll the endpoint from plug to unplug. |

### On Linux, two things are required

Only on Linux. These are the same two requirements the CLI has, but the browser
reports failing them much less clearly, so they are worth stating twice.

1. The udev rule, or every write silently fails. Without read-write access to
   `/dev/hidraw*`, Chromium falls back to opening the device read-only and still
   resolves `open()` successfully — so the page connects, shows your real mixer
   state, and then every control you touch does nothing. There is no error.

   ```console
   $ sudo install -Dm644 udev/60-rode-hidraw.rules /etc/udev/rules.d/
   $ sudo udevadm control --reload
   ```

   Then replug the device.

2. The kernel quirk, or closing the tab can wedge the front panel. A browser
   page cannot hold the HID node open the way a long-running program can:
   closing the tab, navigating away, a renderer crash, or Chrome's Memory Saver
   discarding a background tab all release it — and the discard needs no action
   from you at all. If a physical panel event lands while nothing is polling the
   endpoint, the panel stops responding until a power cycle.

   ```
   usbhid.quirks=0x19f7:0x0038:0x400
   ```

   See [docs/kernel-quirk.md](docs/kernel-quirk.md). The CLI checks for the
   quirk and warns; the web page cannot, since it has no way to read
   `/sys/module/usbhid/parameters/quirks`, so it is on you to have applied it.

### What it does not do

It cannot press the mic-mute button, drive the SMART pads, or touch anything on
the device's video half. Those are CLI or unimplemented territory; see
[Status and scope](#status-and-scope).

## Command line

```console
$ streamerx info
Firmware Version:  1.2.1
Serial Number:     HT0000000-00
Mixer Build:       40aef380#b18bc54b
buttons:           lit 20, unlit 72

$ streamerx gain 24              # preamp, in dB
$ streamerx stream 4 0.0         # kill the hardware loopback
$ streamerx dsp mic              # the whole DSP chain, in real units
```

### Read this first

The device wedges its front panel — pads, encoders and mute buttons all stop
responding until a power cycle — if you touch it while nothing is polling its
HID endpoint. It is a Linux-only failure with a one-line fix:

    usbhid.quirks=0x19f7:0x0038:0x400

[docs/kernel-quirk.md](docs/kernel-quirk.md) explains the cause and the three
ways to apply it, none of which is a kernel recompile. `streamerx` warns when
neither the quirk nor an open session is protecting you.

### Install

Needs a Rust toolchain and Linux. The CLI talks to `/dev/hidraw`, so it is
Linux-only by construction.

```console
$ git clone https://github.com/kovalev-org/streamerx
$ cd streamerx && cargo build --release
$ install -Dm755 target/release/streamerx ~/.local/bin/streamerx
```

Prebuilt static binaries are attached to each
[release](https://github.com/kovalev-org/streamerx/releases).

For access without root, install the udev rule and replug:

```console
$ sudo install -Dm644 udev/60-rode-hidraw.rules /etc/udev/rules.d/
$ sudo udevadm control --reload
```

### Commands

Everything the vendor application does, and some things it does not expose.
Every command with a value also works with the value omitted, in which case it
reads instead of writing. `streamerx --help` is the same list, tersely.

Three conventions run through the whole table:

- `INPUT` is `mic`, `headset` or `wireless`, and defaults to `mic`. All three
  have their own complete DSP chain and their own preamp gain.
- `INPUTID` and `CHANNEL` are the numbers in the left-hand columns of
  `streamerx mixer`. Run it once and keep the output; they are stable.
- Levels are `0.0`–`1.0`, not decibels. `0.71` is the vendor app's unity
  position and what a factory device holds.

#### Looking at the device

| Command | What it does | Values |
|---|---|---|
| `streamerx list` | Enumerate RØDE HID nodes and show which one will be used. Run this first if nothing else works. | — |
| `streamerx info` | Firmware version, serial, mixer build, button brightness, tree health. | — |
| `streamerx mixer` | The strip table: channel, input id, source name, and both faders. The map you need for every other mixer command. | — |
| `streamerx watch 60` | Print the changes the device originates — the front panel, and what the firmware derives for itself. It will not show a write made by another program; the device announces those to nobody. Also holds the HID endpoint open while it runs. | seconds, default `30` |
| `streamerx dump > before.json` | The device's entire state tree as JSON. Do this before anything destructive. | — |
| `streamerx map` | One line per root child, plus the table-width check. | — |
| `streamerx get 'CHANNEL{0}' hpfFrequency` | Read one node, or one property of it. | a path, optional property |

#### Mixer

Each strip has two independent faders: stream is what a recording or a stream
hears, monitor is what your headphones hear.

| Command | What it does | Values |
|---|---|---|
| `streamerx stream 4 0.0` | Set channel 4's stream send. Channel 4 is USB 1 — the host PC — so this is the loopback fix. | channel `0`–`11`, level `0.0`–`1.0` |
| `streamerx monitor 7 0.5` | Set input 7's headphone monitor fader. | inputId `0`–`11`, level `0.0`–`1.0` |
| `streamerx link 0 off` | Unlink a strip's two faders. Required before the monitor fader does anything — see below. | `on`, `off` |
| `streamerx mute 0 on` | Mute a strip in the headphones only; the stream still carries it. | `on`, `off` |
| `streamerx profile streaming` | Apply a mix preset — see below. | `streaming`, `presentation`, `videocall`, `gaming` |
| `streamerx profile` | Show the current preset field and list the names. | — |

> The link gate. `mixLink` is `true` from the factory on every strip, and while
> it is true the firmware ignores the monitor fader entirely — your write
> succeeds, reads back correctly, and does nothing. `link <id> off` first.
> `monitor` and `mute` refuse to act on a linked strip rather than let you write
> into the void.

##### Profiles

> The device does not apply a profile itself. `activeStreamerXMixPreset` on the
> `AUDIO` node selects one — `0` Streaming, `1` Presentation, `2` Video Call,
> `3` Gaming, `-1` Custom — but writing that field alone changes nothing you can
> hear. The vendor app applies profiles by writing the individual faders, and so
> does `streamerx profile`. If you set the field by hand and wonder why the mix
> did not move, that is why.

Each profile is a full state for all seven strips. Relative to Streaming, which
is simply everything up:

| Strip | `streaming` | `presentation` | `videocall` | `gaming` |
|---|---|---|---|---|
| mic (0) | on | on | on | on |
| headset (1) | on | on | on | on |
| wireless (2) | on | on | on | on |
| SMART pads (11) | on | silent | on | on |
| USB 1 / PC (7) | on | on | heard, not sent | heard, not sent |
| HDMI (8) | on | on | off | heard, not sent |
| USB 2 (9) | on | on | off | on |

"on" is both faders at `0.71` and the strip linked. "heard, not sent" is the
interesting one: the strip is unlinked, its stream send is `0.0` and its monitor
stays at `0.71`, so it reaches your headphones and never reaches the stream.
That is a mix-minus — on a video call it is what stops the far end hearing
themselves back.

Note this is the link gate doing exactly what the section above describes. In
every profile, linked strips always have monitor equal to stream; the only
strips whose two faders differ are the unlinked ones. A profile cannot express
"heard but not sent" without unlinking first, because on a linked strip the
monitor fader is ignored.

`custom` is deliberately missing. It is whatever mix you saved in the vendor
app, and it is stored in the app rather than on the device, so nothing here can
reproduce it. A device holding `-1` is on Custom.

Profiles touch only the faders and the link flags. They do not change the
preamp, the DSP, or the SMART-pad content.

> A profile can switch the hardware loopback back on. The loopback fix is USB 1's
> stream send at `0.0`, and a profile writes every strip's stream send — so
> `streaming` and `presentation`, which put USB 1 at `0.71`, undo it. The other
> two happen to leave it off, because "heard, not sent" is a zeroed stream send.
>
> | | USB 1 stream send | loopback after applying |
> |---|---|---|
> | `streaming`, `presentation` | `0.71` | back on |
> | `videocall`, `gaming` | `0.0` | still off |
>
> Re-apply it afterwards if you need it: `streamerx stream 4 0.0`.

#### Preamp and mic mute

| Command | What it does | Values |
|---|---|---|
| `streamerx gain 24` | Preamp gain in decibels. Reads back which mode's gain it set. | `0`–`76`, whole numbers. Refused outside that — the device would store 1000 dB without complaint. |
| `streamerx gain headset 30` | The headset input's own preamp. Each input has its own. | as above, `INPUT` first |
| `streamerx instrument on` | Combo-jack level mode: instrument vs mic. Mic input only. | `on`, `off` |
| `streamerx phantom on` | P48 phantom power. Mic input only. | `on`, `off` |
| `streamerx micmute toggle` | The front-panel mic mute, pressed the way the button presses it. | `on`, `off`, `toggle` |

> Order matters after any reboot. A mode change restores the device's remembered
> gain and bypasses the channel's processing, so run `instrument` →
> `processing` → `gain`, in that order. Gain last, always.

#### Effects

| Command | What it does | Values |
|---|---|---|
| `streamerx dsp` | Print the whole DSP chain in real units — Hz, dB, ratios, milliseconds — next to the raw values. | optional `INPUT` |
| `streamerx dsp wireless` | The same for another input. Mic, headset and wireless each have a full chain. | `mic`, `headset`, `wireless` |
| `streamerx processing on` | Effects on, or bypassed entirely. | `on`, `off` |
| `streamerx advanced off` | Choose the editing mode: `off` gives the three VoxLab dials, `on` gives every parameter. | `on`, `off` |
| `streamerx voxlab 0.75 0.8 0.7` | Set Depth, Sparkle and Punch. Needs `advanced off`. | three values, each `0.0`–`1.0`; refused outside it |
| `streamerx set 'CHANNEL{0}' hpfFrequency d:0.527` | Set any individual effect parameter. Needs `advanced on`. | see [dsp.md](docs/dsp.md) for every parameter and its unit |

The chain, in the order `streamerx dsp` prints it — which is the vendor app's
paging order, and is signal order apart from the exciter:

    high-pass → de-esser → noise gate → compressor → EQ → Aphex → pan

[docs/dsp.md](docs/dsp.md) maps every parameter to its real unit.
[docs/voxlab.md](docs/voxlab.md) says exactly what the three dials change,
including the two things the names do not tell you: Depth is a smile curve that
scoops the mids as much as it lifts the bass, and Punch adjusts the noise gate
as well as the compressor.

#### The unit itself

| Command | What it does | Values |
|---|---|---|
| `streamerx brightness 255 8` | Both button-LED levels: lit, then unlit. Affects all eight buttons. | `0`–`255` each. The vendor app's slider stops at 8. |
| `streamerx brightness active 200` | Just one of the two levels. | `active N`, `inactive N` |
| `streamerx reset --yes` | Factory reset. Erases mixer settings, DSP, preamp mode and gain, and brightness. Keeps the serial, the firmware and the SMART-pad audio. | `--yes` is required |

#### Raw tree access

Anything the named commands do not cover. Addresses are `TYPE{n}` — see
[docs/addressing.md](docs/addressing.md), and do not use raw child indices.

| Command | What it does | Values |
|---|---|---|
| `streamerx set 'MIX{70}' mixMute b:true` | Write one property. Reads it back in a fresh session and fails loudly if it did not take. | `d:` double, `i:` int, `b:` bool, `s:` string |
| `streamerx batch < writes.txt` | Apply many `PATH PROP VALUE` lines in one session. Much faster than repeated `set`, and the only sane way to restore a dump. | one write per line on stdin |

#### A first session

```console
$ streamerx list                     # is it there, and which node
$ streamerx mixer                    # learn your channel and input numbers
$ streamerx dump > before.json       # a way back
$ streamerx stream 4 0.0             # stop the desktop audio leaking into your stream
$ streamerx gain 24                  # preamp to taste
$ streamerx advanced off             # use the three dials
$ streamerx voxlab 0.75 0.8 0.7      # depth, sparkle, punch
```

## Library

```rust
use std::time::Duration;
use streamerx::{Event, Streamer};

let mut dev = Streamer::open_default()?;
let tree = dev.sync()?;                          // the device's whole state

// The device pushes every change it makes for itself — a knob turned, the mute
// button pressed, the parameters it derives from a VoxLab dial.
for ev in dev.pump_collect(Duration::from_millis(200))? {
    if let Event::Property { path, prop, value } = ev {
        println!("{path:?} {prop} = {}", value.to_json());
    }
}

// It pushes nothing when SOMEONE ELSE writes. Call sync() on a timer for that;
// `Node` is `PartialEq`, so comparing tells you whether anything moved.
```

That second comment is the part to read twice. Pumping tracks the hardware, not
the device's state, and the cache looks authoritative either way. If the vendor
application or another process can write while your program runs, re-read.

Holding a `Streamer` keeps one HID session open for its lifetime, which also
means a program built on this library is panel-safe by construction — it is
holding the endpoint open, so the wedge above cannot happen while it runs.

Change notification is a library API. There is deliberately no daemon: the
kernel quirk does the job in the kernel, and an application already holds its
own session.

The crate has no dependencies. Turning off the default `hidraw` feature leaves
the pure half — the codec, addressing, the DSP curves, VoxLab, the profiles and
the fader taper — which is what the web GUI compiles to WebAssembly.

## Documentation

| | |
|---|---|
| [protocol.md](docs/protocol.md) | the wire protocol — transport, HELLO, message types, value encoding |
| [addressing.md](docs/addressing.md) | how to name a node, and why raw indices are a trap |
| [kernel-quirk.md](docs/kernel-quirk.md) | the panel wedge, and the fix |
| [dsp.md](docs/dsp.md) | every DSP parameter mapped to its real unit |
| [fader.md](docs/fader.md) | the measured mixer taper, and why 0.71 is −6 dB |
| [voxlab.md](docs/voxlab.md) | what Depth, Sparkle and Punch actually change |
| [hazards.md](docs/hazards.md) | the ways this device will mislead you |

Claims in the docs are marked where they matter: measured against the hardware,
inferred from measurements, or unresolved. Where a documented value failed a
test it says so rather than quietly presenting a guess — see `compressorRatio`
in [dsp.md](docs/dsp.md).

## Hardware loopback

Out of the box the device folds its own USB playback back into its capture
stream, so anything recording it hears the desktop audio. It is one write:

```console
$ streamerx stream 4 0.0
```

It does not survive a factory reset, a vendor-application session, or
`streamerx profile streaming` / `presentation` — all of which write USB 1's
stream send back up. Check it rather than assuming it.

## Status and scope

The protocol is solved and every device parameter is readable and writable. The
open questions that remain need hardware not to hand — a wireless transmitter, a
TRRS headset, a RØDE USB microphone.

Tested against firmware 1.2.1 on a Streamer X. The tree schema is shared with
larger RØDECaster models, so much of this may apply to them, but none of it has
been tested on one.

Two front ends: the [web GUI](#web-gui) and the CLI. Both sit on the same
library, and the page compiles that library to WebAssembly rather than
reimplementing the protocol, so the two cannot drift apart. No native desktop
GUI is planned.

## Contributing

Bug reports and protocol findings are welcome. If you are reporting device
behaviour, please say what you measured and how — this project distinguishes
measurement from inference throughout, and a report that keeps them apart is far
more useful than one that does not.

Two things to know before testing on your own unit: read
[hazards.md](docs/hazards.md) first, and `streamerx dump > before.json` before
anything that writes.

## Disclaimer

This is not an official RØDE project. It is not affiliated with, endorsed by,
authorised by, sponsored by, or supported by RØDE Microphones or any of its
subsidiaries. RØDE has not reviewed it and has no involvement in it. "RØDE",
"Streamer X" and "RØDECaster" are trademarks of their respective owners, used
here only to say which hardware this software talks to.

Use it at your own risk. Everything here was worked out by observing one
device's own USB traffic, for interoperability. There is no vendor specification
behind it, so:

- It writes directly to your hardware, including to fields no vendor interface
  exposes. That is the point of the project, and it is also the risk.
- Undocumented writes can leave the device in states the vendor application
  cannot undo. Two are known and documented: one field can invert the mic mute
  until a power cycle, and touching the front panel with the HID endpoint
  unpolled wedges it until a power cycle. Others plausibly exist and have not
  been found. This is why `docs/hazards.md` exists and why unknown opcodes are
  deliberately never swept.
- `streamerx reset --yes` is a real factory reset and erases your settings.
- Everything here is measured on a single Streamer X on firmware 1.2.1. A
  different unit, a different model or a firmware update may behave differently,
  and a firmware update could break this software entirely.
- Your warranty and support relationship with RØDE are between you and RØDE.
  This project cannot speak for them and makes no claim about how they treat
  third-party software.

The authors and contributors accept no liability for damage to hardware, lost
configuration, lost recordings, or anything else arising from using this
software. That is not merely a preference — it is the warranty disclaimer and
limitation of liability in both licences below, in plain words.

Read [docs/hazards.md](docs/hazards.md) before writing to a device you care
about, and run `streamerx dump > before.json` first.

## Licence

Dual-licensed under either

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option. Both carry an explicit "AS IS", no-warranty clause; see
[Disclaimer](#disclaimer) for what that means here in practice.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this work by you, as defined in the Apache-2.0 licence, shall
be dual-licensed as above, without any additional terms or conditions.
