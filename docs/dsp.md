# DSP parameters and their real units

Almost every DSP parameter is a **normalised double in 0.0–1.0**. This file maps
each to its real unit. The library implements the same curves:

```rust
streamerx::dsp::to_unit("hpfFrequency", 0.527046)   // -> Some((70.0, Unit::Hz))
streamerx::dsp::from_unit("hpfFrequency", 70.0)     // -> Some(0.527046)
streamerx::dsp::show("compressorRatio", 0.40825)    // -> Some("2.0:1")
```

`from_unit` returns `None` for a value the parameter cannot represent. The device
clamps nothing, so that refusal is the only guard between a typo and a silently
nonsensical setting.

    streamerx dsp [mic|headset|wireless]      print a whole chain, both forms

## Three inputs have a full chain, not one

The **mic** (`CHANNEL{0}`), **headset** (`CHANNEL{1}`) and **wireless**
(`CHANNEL{2}`) inputs each own a complete copy of every parameter below *and*
their own preamp gain (`INPUTSOURCE{0|1|2}`) — exactly the three inputs the
vendor application gives a gear icon to.

Same property names, different row. Resolve a chain by `channelInputSource`,
never by ordinal. Only the mic's chain ships *tuned*; the other two hold
defaults, which is a different statement from being inert.

## High-pass filter

    hpfFrequency   Hz      = 20 + 180 * v^2
    hpfSlope       dB/oct  = 6 + 18 * v        a switch: only 0, 1/3, 2/3, 1 occur

`hpfLowerOn` and `hpfHigherOn` accept writes and read back, and are **inert** —
measured across the range with `hpfFrequency` itself moving the signal in the
same session as the control.

## Noise gate

    noiseGateThreshold  dB  = -60 + 60 * v
    noiseGateAttack     ms  = 0.1 * 10000^v
    noiseGateHold       ms  = 50 * 40^v
    noiseGateRelease    ms  = 50 * 40^v
    noiseGateRange      dB  = -100 + 100 * sqrt(1 - v)
    noiseGateHysteresis %   = 100 * v

`noiseGateRange` is **inverted**: `v = 0` is 0 dB (no attenuation), `v = 1` is
−100 dB. It is a JUCE `NormalisableRange(-100, 0, skew = 2.0)` driven by the
inverted proportion `1 - v`, and it fits to a maximum residual of 7e-15 dB over
eleven points — an identity, not a fit. The inverse is `v = 1 - (1 + dB/100)^2`.

## Compressor

    compressorThreshold dB  = -60 + 60 * v
    compressorRatio     :1  = 1.5 + 3 * v^2      *** see below ***
    compressorAttack    ms  = 0.1 * 100^v
    compressorRelease   ms  = 5 * 40^v
    compressorGain      dB  = 9 * v

> ### `compressorRatio` does not match the hardware
>
> The threshold is real — the knee moves with the written value. **The ratio is
> not.** Sweeping it across its full range at a fixed threshold and level moves
> the gain reduction by about 2 dB where this curve predicts 17 dB, and the value
> reads back correctly at every step.
>
> Measured against a calibrated control — the de-esser, whose ratio curve *is*
> confirmed, run on the same channel at the same threshold and level minutes
> apart — the compressor's **effective ratio is roughly 1.2:1 rising to 1.4:1**
> across a range this curve displays as 1.5:1 to 4.5:1. Three independent methods
> agree on that. The field is not inert (a sweep is monotonic over its top five
> points); it just does about a third of what it says.
>
> The correct formula is **unresolved** — a soft knee, a different law and a
> fixed downstream limit are not separated. The practical rule does not depend on
> which: **never present `compressorRatio`'s displayed value to a user as a gain
> reduction.**

Note also that a **master compressor sits downstream of the channel strip** and
is on from the factory (`MASTERCHANNEL.masterCompellorOn`). Any measurement of
the channel compressor is measuring the two in series unless you turn it off.

## De-esser

    deesserThreshold    dB  = -60 + 60 * v      shares the compressor's curve
    deesserRatio        :1  = 1 + 9 * v^2
    deesserAttack       ms  = 0.1 * 100^v
    deesserRelease      ms  = 50 * 40^v         the gate's curve, not the compressor's
    deesserGain         dB  = 9 * v
    deesserFrequency    Hz  = 1000 * 8^v

**This is the dynamics unit whose documentation survives contact with a signal.**
Measured: live and frequency-selective (16.7 dB of reduction in band against a
flat 0.5 dB out of band on the same sweep); `deesserThreshold` moves the knee
−9.02 dB for a −10 dB write; and `deesserRatio = 1 + 9v²` is **confirmed** to a
worst error of 0.026 over seven points, on a test that assumes no rig
calibration at all.

`deesserFrequency` is genuinely the detector's corner, but the sidechain is a
**roll-off, not a band-pass** — a tone below the corner is attenuated in the
detector, not excluded. A probe 0.27 octaves under the corner still drew 11.9 dB;
half strength lands about 0.8 octaves above the probe. Do not model it as a gate.

`deesserAttack` and `deesserRelease` are unverified: a steady-tone rig cannot see
a time constant. The same is true of every attack and release above.

## Equaliser

    eqLowShelf   Hz  = 20   + 180   * v^2      shares the HPF's exact curve
    eqMidBell    Hz  = 200  + 1800  * v^2
    eqHighBell   Hz  = 2000 + 10000 * v^2
    eqLowGain    dB  = -12 + 24 * v
    eqMidGain    dB  = -12 + 24 * v
    eqHighGain   dB  = -12 + 24 * v

`eqLowQ`, `eqMidQ` and `eqHighQ` accept writes and read back, but the vendor
application shows no Q control, so there is no readout to calibrate against and
no unit is claimed for them here.

## Aphex

    aphexBBTune     Hz  = 60  + 252  * v^2      Big Bottom
    aphexBBDrive    %   = 100 * v               labelled "DRIVE"
    aphexAETune     Hz  = 600 + 4400 * v^2      Aural Exciter
    aphexAEMix      %   = 100 * v               labelled "HARMONICS"

Both effects genuinely synthesise harmonics. If you test the Aural Exciter, probe
**above** its tune point — at a frequency below it, it reads as inert.

## Pan

    channelPan  = 200 * v - 100     negative Left, 0 centre, positive Right

`channelPanOn` gates it. Measured on the mic row as a textbook pan: `0.0` is hard
left, `1.0` is hard right, `0.5` is centre, and the law holds the per-channel
level roughly constant so the sum drops ~3 dB at the extremes — a 0 dB-centre
pan, not equal-power.

It is inert on the USB input, which makes sense: that source is already stereo,
so there is nothing to place.

## VoxLab

When `channelAdvancedProcessing` is `false`, three macro dials — `channelDepth`,
`channelSparkle`, `channelPunch` — drive the whole chain, and **the device
expands them itself** into the individual parameters above. Turning Advanced back
off makes the device recompute and overwrite the derived parameters, exactly as
the vendor application warns. Save the channel first.

## The shapes, at a glance

Three families cover everything:

- **linear** `a + b*v` — thresholds, gains, hysteresis, pan, HPF slope
- **quadratic** `a + b*v²` — every frequency except the de-esser's, and the ratios
- **exponential** `a * b^v` — every time constant, and `deesserFrequency`

plus the single square-root case, `noiseGateRange`.

Frequencies being quadratic rather than logarithmic is unusual for audio, but
unambiguous: the first differences of the sampled values are exactly arithmetic —
`eqHighBell` steps 100, 300, 500, 700, rising by 200.

## Provenance

Every curve here except `noiseGateRange`, `deesserRatio` and `channelPan` was
fitted to the **vendor application's own displayed numbers** and cross-checked
against each parameter's default — a value nobody chose for the test. Those three,
plus `compressorThreshold`, `deesserThreshold`, `deesserFrequency`,
`hpfFrequency` and the EQ bands, have additionally been measured against a real
signal.

`compressorRatio` was measured and **failed**, which is why it carries a warning
rather than a correction.
