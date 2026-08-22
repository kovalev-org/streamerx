# Hazards

Things this device does that will cost you a day if you meet them by surprise.
Each one is measured, not theorised.

> **Read this before writing to a device you care about.** This project is
> unofficial and unaffiliated with RØDE, there is no vendor specification behind
> it, and it writes directly to your hardware — **at your own risk**. The list
> below is what has been *found*; it is not a guarantee that nothing else can go
> wrong. `streamerx dump > before.json` first. See the README's Disclaimer.

## A read-back is not a confirmation

The device never acknowledges a write. Reading the value back in a fresh session
is necessary — `streamerx set` does it and fails loudly on mismatch — but it is
**not sufficient**. Several properties accept a write, return exactly what you
wrote, and do not describe the hardware:

| property | what actually happens |
|---|---|
| `mixLevelWithAnchor` on a linked row | the firmware ignores the whole cell (see below) |
| `emergencyMuteActive` written directly | sets the flag without moving the mute — and can leave the mute **inverted** until a power cycle |
| `inputMicrophoneType` after a reboot | the tree keeps its old value while the hardware has booted to mic |

Confirm against the audio, an LED, or a person. Not against the tree.

## The link gate

`MIX{inputId * 10}.mixLink` is **`true` from the factory on all 120 rows.** While
it is true, the firmware **ignores the entire `MIX` cell** — level and `mixMute`
both — and the monitor simply follows the stream send.

Your writes still succeed and still read back correctly. This single fact is
behind most of the wrong conclusions this protocol has produced.

    streamerx link <inputId> off      # first, always

`streamerx monitor` and `streamerx mute` refuse to act on a linked row rather
than let you write into the void.

## `channelCueEnable` silences the headphones from any channel

Setting `channelCueEnable = true` on **any** live `CHANNEL` row drops the
headphone bus by about 70 dB — including from a row carrying no audio at all.
Measured on all seven live rows, seven for seven, recovering every time on
`false`.

It leaves `STREAMERXSTREAMMIX` untouched, so **the stream sounds perfect and only
the person wearing the headphones knows.** Larger RØDECaster models have a
dedicated cue output; a Streamer X does not, so cue plausibly routes the monitor
to a bus with no jack behind it.

One bool, and the operator's audio is gone with nothing on the panel to explain
it. Know what it does before you expose it.

## Never write `emergencyMuteActive`

Use `streamerx micmute`, which presses `mutePressed` the way the physical button
does. Writing `emergencyMuteActive` directly sets a flag without moving the mute,
and can leave the mute inverted until the device is power-cycled.

## After any reboot, re-assert the input mode

The hardware boots to **mic** while `inputMicrophoneType` keeps its pre-boot
value. No field in the tree witnesses the real mode.

The input encoder's LED ring does: **pink is mic, blue is instrument.** (Cyan is
wireless and green is headset — the ring is only pink/blue when the input is in
mic-or-instrument mode.)

This applies to *any* reboot, including one the device performs itself to clear a
wedge, so the desync can appear with nobody having touched anything.

A mode change has **two side effects**: the device restores its remembered gain
for the new mode, and it bypasses the channel's processing. So the order is
fixed:

    streamerx instrument on      # 1. mode
    streamerx processing on      # 2. processing
    streamerx gain 20            # 3. gain — last

And `instrument on` is **not idempotent with respect to gain.** When the tree
already agrees, the command drives through the other mode to force the hardware
to follow, and that round trip resets *both* remembered gains. Any gain you write
before it is discarded.

## Factory reset

`streamerx reset --yes` writes one bool, exactly as the vendor application's
**Device Configuration → Reset Device** button does. The device reboots without
replying, is off the bus about 15 seconds, and comes back about 25 seconds after
the write on a new address with a new `/dev/hidraw` node.

**Dump first.** That file is the only record of what you had:

    streamerx dump > before.json

| wiped | kept |
|---|---|
| the channel DSP | the serial number |
| the preamp mode and both gains | the firmware version |
| the stream sends | the SMART-pad `.wav` content — all files and all pad rows come back byte-identical |
| the button brightness | |

Restore by diffing `before.json` against a fresh dump and replaying the
differences through `streamerx batch` — but **read the lines before you run
them**, because a diff cannot tell a control from a read-only mirror, and writing
a mirror is how the mute above gets inverted.

Restore in the order mode → processing → gain, for the reason in the previous
section.

## A mix preset is a label, not an action

`AUDIO.activeStreamerXMixPreset` names which of the four profiles is selected —
`0` Streaming, `1` Presentation, `2` Video Call, `3` Gaming, `-1` Custom. Writing
it **applies nothing.** The field changes, reads back, and not one fader moves.

The vendor application applies a profile by writing the individual faders and
link flags itself; the preset field is bookkeeping that records which set it
wrote. `streamerx profile <name>` does the same thing. See the README's Profiles
section for what each one sets.

This is the read-back trap in a different costume: the write is real, the field
is real, and the thing you wanted did not happen.

## The vendor application undoes host configuration

The vendor app pushes its cached configuration on connect — dozens of writes onto
a factory device — so **anything you set from the host is undone by launching
it**. It also repairs the schema it finds, inserting nodes and creating
properties the device lacks, which is why a device the app has met has more nodes
than a factory one until it is reset.

Corollary for library authors: those extra properties are **not** present on a
device that has never met the vendor app. Do not write code that assumes they
exist.

## Do not sweep unknown opcodes

Unknown opcodes return silence rather than an error, so a sweep cannot
distinguish "nothing there" from "something happened". The space plausibly
contains factory-reset, reboot and firmware-update commands.

The related `SYSTEM` request flags — `updateRebootRequested`, `powerOffRequest`,
`updateResetAppRequested`, `updateResetAfterFWURequested` — are deliberately
untested for the same reason. The last of those reaches a USB-transfer mode in
which the device drops its audio interfaces entirely.

Everything needed goes through the ValueTree.
