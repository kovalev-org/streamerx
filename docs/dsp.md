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
                                              ** the FILTER rolls off at TWICE this **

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


## Four fields that do nothing

These live on the `CHANNEL` row, accept a write, and read back perfectly. They
also do nothing to the audio, measured:

| field | what was measured |
|---|---|
| `hpfLowerOn`, `hpfHigherOn` | All four combinations of the pair, at **both** 12 and 24 dB/oct, ten probe tones from 35 Hz to 400 Hz. Largest departure from both-off: **0.65 dB** — while the filter itself moved the same tones **96 dB** in the same readings. |
| `channelPanL`, `channelPanR` | Swept `(0,1) (1,0) (0,0) (1,1)` as integers **and** as doubles, on two different channels. The L−R gap stayed inside 25.19–27.12 dB, while `channelPan` moved the same signal **260 dB** in the same session. |

They are therefore **absent from `dsp::CHAIN`**, so neither `streamerx advanced`
nor a GUI built on it offers a control that cannot control anything. The
`dsp::INERT` table records each one with the measurement that retired it, and a
test asserts the two lists never overlap again.

`streamerx set` and `streamerx dump` still reach them. This is a statement about
what is worth *showing*, not a claim that the firmware lacks the field — and
"inert" means inert **where it was looked at**. A pair of flags that survives ten
probe tones at two slopes is not proven inert at every setting that exists; it is
proven not worth a knob.

## The EQ Q controls have a measured unit

The vendor app has no Q control, so these three had no displayed number to
calibrate against and were long carried as "live but uncalibrated". Measured
2026-08-24 through the loopback rig on **all three bands**: each boosted to
maximum in turn with the other two switched out, probed on a grid placed in
octaves either side of that band's own centre, and Q read off the −3 dB
bandwidth of the peak.

| travel | low | mid | high | shipped mean |
|---|---|---|---|---|
| 0.00 | 1.11 | 1.03 | 1.08 | 1.07 |
| 0.25 | 2.38 | 1.83 | 2.50 | 2.24 |
| 0.50 | 6.33 | 5.25 | 6.74 | 6.11 |
| 0.75 | 9.91 | 10.89 | 13.43 | 11.41 |
| 1.00 | 18.03 | 20.66 | 20.48 | 19.72 |

Shipped as `dsp::EQ_Q` — a table, not a fit, because the law is neither a
formula nor tidily monotone. The three bands agree within the scatter of the
method, so one table serves all of them.

**The probe grid has to follow the centre frequency**, and an earlier table
published here did not. A fixed-Hz grid cannot resolve a high-Q bell: at Q = 20
the −3 dB band is 50 Hz wide at 1 kHz and 225 Hz at 4.5 kHz, so sampling
off-centre makes the peak look lower *and* the band look wider — it understates
Q exactly where Q is highest. That first attempt reported the law "saturating
near Q = 10" and this document printed its numbers (0.79 … 10.07). **Both are
withdrawn**: on a centre-relative grid Q keeps climbing to ~20.

**`eqLowShelf` names the frequency, but the band measures as a BELL.** Its lift
holds at ~12.7 dB and falls away on *both* sides of 200 Hz, which a shelf does
not do. The earlier claim here that the low band is a shelf "where Q shapes the
transition rather than a bandwidth" is **withdrawn** — it was read off the
property name, not measured. Peak height is flat across the whole Q travel on
all three bands: they narrow, they do not shrink.

The peak measured 11.7–12.1 dB against the +12 dB `eqMidGain` predicts, which is
the first acoustic confirmation of that gain curve.

## The compressor is not a textbook compressor

Measured twice with a level ramp and once with steady tones held 2.5 s each:

- the displayed **ratio is accurate** — a nominal 4.5:1 measures 4.2–6.1:1
- the **knee is wide**, roughly 30 dB, so the full ratio only arrives 15–20 dB
  above the threshold
- **gain reduction is clamped at ≈12.6 dB.** Confirmed by two independently
  built rigs: the clamp sits in the gain computer *before* make-up gain (adding
  +9 dB of make-up caps net reduction at 12.6−9.0), and is independent of
  threshold, ratio, time constants, processing mode and everything downstream.
  Below the clamp the compressor tracks its displayed ratio faithfully.
  Above it, reduction stops *growing* — it does not stop happening: quiet
  material still gets ~0 dB and loud material still gets 12.6 dB, which is a
  12 dB compression of the dynamic range. At sane thresholds the clamp is not
  reached at all: at −20 dB it is still compressing at 2.26:1 at full scale
- it is **frequency-independent** (0.06 dB spread, 100 Hz–3 kHz) and gives about
  0.8 dB less reduction on pink noise than on a sine, which is crest factor

Anything drawing a compressor curve for this device needs the knee and the
ceiling, or it draws a compressor the hardware does not contain.

## The high-pass slope is labelled at half its real value

`hpfSlope` above transcribes what the vendor app *prints*. MEASURED in audio,
twice, with the corner at 200 Hz and the fit taken where the roll-off is
asymptotic, the filter falls at **twice** that:

| the app prints | the filter does |
|---|---|
| 6 dB/oct | 12.0 |
| 12 dB/oct | 23.9 |
| 18 dB/oct | 35.9 |
| 24 dB/oct | ~46 (measurement floor-limited; ~47 excluding the lowest probe) |

Repeatable to 0.6 dB/octave between runs. The curve is kept as-is because it
reproduces the app's display, which is what a user comparing the two will see —
but anything **drawing** the filter, or reasoning about how much it removes,
must double it.

`hpfSlope` is also a **four-position switch** that the tree exposes as a
continuous field. Writing 0.5 — nominally 15 dB/oct — measured 35.7 and 35.4,
indistinguishable from the 18 position and nowhere near 30. Intermediate values
snap; they do not interpolate.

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
