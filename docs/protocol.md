# The wire protocol

The Streamer X keeps its **entire configuration in a single JUCE `ValueTree`**,
and the vendor application is only a remote editor for it. There are no
per-feature opcodes. Everything — a fader, the phantom power, a DSP coefficient,
the factory reset — is a property write into that tree.

    host                                            device
      |---- HELLO (ad 10 a7 b0) -------------------->|
      |<--- full ValueTree, ~60 KB ------------------|
      |---- 0x01 [path][property][value] ----------->|   set a property
      |<--- 0x01 [path][property][value] ------------|   the device's own pushes
      |---- 0x03 [path][index][subtree] ------------>|   insert a child node

## Transport

The device exposes several HID collections. The one that carries this protocol
is the **vendor collection**, identified by a report descriptor beginning
`06 00 ff` (usage page `0xFF00`).

| | |
|---|---|
| USB IDs | `19f7:0038` — audio and control. (`19f7:0051` is the separate video function and speaks something else.) |
| Node | `/dev/hidraw*`, but the number moves between replugs — match on the descriptor, never on the number |
| Report size | 256 bytes in, 256 bytes out |
| Direction | interrupt IN for device→host, output reports for host→device |

Never resolve the device by hidraw number. `streamerx list` matches vendor
`19F7` and picks the collection whose descriptor starts `06 00 ff`.

Messages larger than one report are split across consecutive reports; the
initial state dump is ~60 KB and arrives as a long run of them.

## HELLO

Four bytes, `ad 10 a7 b0`, captured verbatim from the vendor application. Send
it and the device replies with its whole tree. What the bytes *mean* is unknown
— the value appears as a single literal in the vendor binary with no surrounding
structure that explains it.

Sending HELLO has a side effect worth knowing: once **any** HELLO has been sent
since boot, the device begins pushing a report on its vendor interrupt-IN
endpoint on every physical panel event. On Linux that interacts badly with how
`usbhid` polls. See **[kernel-quirk.md](kernel-quirk.md)** — read it before you
write anything.

## Message types

| Type | Meaning |
|---|---|
| `0x01` | set one property on one node |
| `0x02` | a full state tree |
| `0x03` | insert a child node at an index |

A `0x01` message is a path, a property name and a typed value. The device
**never acknowledges a write.** There is no ACK, no NAK, and no error report —
an unknown opcode simply produces silence. The only way to know a write landed
is to read the value back in a **fresh session**.

Read-back is necessary but not sufficient: several properties accept a write and
return exactly what you wrote without describing the hardware at all. See
**[hazards.md](hazards.md)**.

`0x03` exists because the vendor application carries its own idea of the schema
and **repairs the device to match** — inserting nodes the device lacks and
creating missing properties with ordinary writes. This is why a device the
vendor app has connected to has more nodes than a factory one, and why it never
returns to the factory shape until it is reset.

## Value encoding

Values use JUCE's `var` serialisation. The types this device actually uses:

| Tag | Type | Encoding |
|---|---|---|
| int32 | integer | little-endian `i32` |
| double | float | little-endian IEEE-754 `f64` |
| bool | boolean | a single byte |
| string | text | length-prefixed, NUL-terminated |

Most continuous parameters are **normalised doubles in 0.0–1.0** and are mapped
to real units (Hz, dB, ratios, milliseconds) by per-parameter curves. Those
curves are in **[dsp.md](dsp.md)**; the library exposes them as
`streamerx::dsp::to_unit` and `from_unit`.

A few properties are strings that encode two numbers, notably
`mixLevelWithAnchor`, which is `"position|anchor"` — for example `"0.7|-1"`. The
anchor half is inert: sweeping it from −100 to +100 moves the audio by less than
half a decibel, while the position half in the same string spans 86 dB.

## Node paths

A path is a chain of segments separated by `/`. Address by **table row**, never
by raw child index — raw indices are session-scoped and change when the tree
gains or loses nodes. The rules, and why they matter, are in
**[addressing.md](addressing.md)**.

    MIX{70}                  row 70 of the MIX table
    SOUNDPADS{0}/PAD{5}      a child inside a node

## Worked example

Zeroing the host's stream send — the write that kills the hardware loopback:

    streamerx set 'STREAMERXSTREAMMIX{4}' streammixmixLevel d:0.0

resolves `STREAMERXSTREAMMIX{4}` to a child index in the *current* session, then
emits one `0x01` message carrying that path, the property name
`streammixmixLevel`, and a double `0.0`. The device sends nothing back. The CLI
then opens a fresh session, reads the property, and fails loudly if it does not
match.

## Change notification, and its limit

The device pushes a `0x01` message whenever it changes something **itself**: a
front-panel encoder turned, a mute button pressed, each of the ten parameters
the firmware derives when a VoxLab dial moves. Hold a session open and read the
interrupt-IN endpoint and those arrive unprompted.

It does not push anything when a **host** writes — not to the writer, and not to
any other session. MEASURED 2026-09-01: a `streamerx watch` session was held
open while a second process wrote `channelBypassProcessing` twice. The watcher
logged four `0x02` full trees and **zero** `0x01` property messages.

Those four trees were not notification. Each `streamerx` command sends its own
HELLO — one to read, one to verify the read-back — and on Linux `usbhid`
delivers an input report to every process that has the `hidraw` node open, so
the watcher received copies of trees it never asked for. A program that holds
one long session, which is what the vendor application does, produces none of
them. Do not build on the broadcast.

> The positive control matters here, because the finding is a null. Those four
> trees arrived *through the watching session's own receive path*, during the
> window, so that path was demonstrably live and a property push would have been
> seen. `watch` does print property events; it had nothing to print.

The consequence for anything long-running: **a subscription tracks the hardware,
not the device's state.** To see a write made by the vendor application, another
process or a second browser tab, re-read the tree on a timer and compare. A
HELLO and the ~62 KB tree that answers it measure about 180 ms, which is what
sets a sensible interval — the web GUI re-reads every two seconds.

Re-reading this often does not endanger the front panel. The hazard in
[kernel-quirk.md](kernel-quirk.md) is a physical event landing on an endpoint no
process is polling; a program looping on a HELLO is by definition holding the
node open, which is the condition that makes it safe.

## What is not decoded

- The meaning of the four HELLO bytes.
- The video function (`19f7:0051`, usage page `0xFFA0`), which is a separate
  protocol and is not touched here.
- Metering. The device never pushes meter data over HID, even with
  `GUI.broadcastMeters` set. The vendor application uses a network transport for
  metering on the models that have one; a USB-only device does not expose it.

Unknown opcodes are **deliberately not swept**. The space plausibly contains
factory-reset, reboot and firmware-update commands, and unknown opcodes return
silence rather than an error, so a sweep cannot tell "nothing there" from
"something happened". Everything needed goes through the ValueTree anyway.
