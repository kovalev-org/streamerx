# VoxLab — what Depth, Sparkle and Punch actually do

The vendor application offers two ways to edit a channel. **Advanced** exposes
every effect parameter individually. With Advanced **off** you get three dials
instead — Depth, Sparkle and Punch — and those three drive ten of the real
parameters underneath.

    streamerx advanced off               # the dials only work with Advanced OFF
    streamerx voxlab 0.75 0.80 0.70      # depth, sparkle, punch — each 0.0..1.0
    streamerx voxlab                     # read them back

**The device does the expansion itself, in firmware.** Write a dial and the
device pushes the derived parameters back unprompted. You do not need any of the
arithmetic below to use the dials — it is here so you know what you are changing.

Two things to know before you turn one:

- **The dials are inert while Advanced is on.** Writing `channelDepth` with
  Advanced on changes that one property and nothing else.
- **Turning Advanced off resets the derived parameters.** The vendor app warns
  "Disabling Advanced will reset all parameters" and it means it. Save the
  channel first if you have tuned it by hand.

All three dials work on **all three processed inputs**, not just the mic:

    streamerx advanced headset off
    streamerx voxlab headset 0.75 0.80 0.70

## The three sets are disjoint

No parameter is driven by two dials, which is what makes each one predictable:

| dial | drives |
|---|---|
| **Depth** | `eqLowGain`, `eqMidGain`, `eqHighGain`, `aphexBBDrive` |
| **Sparkle** | `aphexAEMix` — and nothing else |
| **Punch** | `compressorGain`, `compressorThreshold`, `deesserThreshold`, `noiseGateThreshold`, `noiseGateRange` |

---

## Depth — a smile curve plus Big Bottom

RØDE describes it as enhancing "the low end… richness and tighter bass
articulation". What it measurably does is broader than that:

| parameter | depth 0.0 | 0.6 *(factory)* | 1.0 |
|---|---|---|---|
| `eqLowGain` | 0 dB | +1.80 dB | **+3.00 dB** |
| `eqMidGain` | 0 dB | −0.90 dB | **−1.50 dB** |
| `eqHighGain` | 0 dB | +1.80 dB | **+3.00 dB** |
| `aphexBBDrive` | 0 % | 54 % | **90 %** |

**The EQ move is a smile, not a bass boost.** Low and high rise together by the
same amount, and the mid is cut by half that. So Depth scoops the midrange as
much as it lifts the bottom — the "depth" comes from the combination of that
scoop with Big Bottom's harmonic generation, not from a low shelf alone.

If what you want is *only* low end, Depth is the wrong control: it will take
3 dB of top with it. Use Advanced mode and move `eqLowGain` by itself.

    eqLowGain    = 0.5 + 0.125  * depth
    eqMidGain    = 0.5 - 0.0625 * depth
    eqHighGain   = 0.5 + 0.125  * depth
    aphexBBDrive = 0.9  * depth

## Sparkle — one parameter

| parameter | sparkle 0.0 | 0.6 *(factory)* | 1.0 |
|---|---|---|---|
| `aphexAEMix` | 0 % | 54 % | **90 %** |

    aphexAEMix = 0.9 * sparkle

That is the entire control. Sparkle is a relabelled Aural Exciter mix knob — it
touches no EQ band and no dynamics. It never reaches 100 %: full Sparkle is 90 %
mix.

The Aural Exciter synthesises harmonics above its tune point (`aphexAETune`,
3500 Hz by default), which Sparkle does **not** move. So Sparkle changes *how
much* of the effect you hear, never *where* it acts.

## Punch — dynamics, and it tightens the gate

RØDE: "add subtle compression… **It will also adjust the noise gate**." That
second sentence is the one to read twice, because nothing about the word "punch"
suggests a gate.

| parameter | punch 0.0 | 0.6 *(factory)* | 1.0 |
|---|---|---|---|
| `compressorThreshold` | −14.00 dB | −23.60 dB | **−30.00 dB** |
| `compressorGain` (makeup) | 0 dB | +1.80 dB | **+3.00 dB** |
| `deesserThreshold` | −25.00 dB | −28.00 dB | **−30.00 dB** |
| `noiseGateThreshold` | −45.00 dB | −39.00 dB | **−35.00 dB** |
| `noiseGateRange` | 0 dB | −15.11 dB | **−20.03 dB** |

Reading across: turning Punch up drops the compressor threshold by 16 dB and
adds 3 dB of makeup to compensate — more compression, level restored. It also
lowers the de-esser threshold by 5 dB, so sibilance is caught sooner.

**And it makes the gate real.** At Punch 0 the gate's range is 0 dB — the gate is
effectively doing nothing however it is triggered. As Punch rises the range
deepens to −20 dB *and* the threshold rises 10 dB, so the gate both closes harder
and closes sooner. If you turn Punch up and quiet passages start disappearing,
that is the gate, not the compressor.

    compressorGain      = punch / 3
    compressorThreshold = 23/30    - (4/15) * punch
    deesserThreshold    = 7/12     - (1/12) * punch
    noiseGateThreshold  = 0.25     + punch / 6
    noiseGateRange      = 0.360555 * sqrt(punch)

Note that `noiseGateRange` is the one **square-root** relationship among the ten;
the other nine are exactly linear. It matters because the gate deepens fastest at
the bottom of the dial: the first tenth of Punch already brings −6 dB of gating.

## Accuracy

The nine linear formulas fit their captured sweeps to a maximum residual around
1e-8 — float32 epsilon, meaning these are the constants the firmware uses rather
than a curve fitted to them. Note the shape of the coefficients: 1/8, 1/16, 9/10,
1/3, 4/15, 1/12, 1/6. Hand-chosen numbers, not regression output.

Verified by predicting from the host and comparing with what the device actually
derived, at dial settings away from the sweeps: worst error 1.3e-7 over all ten
parameters.

The library exposes the same expansion as `streamerx::voxlab`, which is useful
for showing a user what a dial position *would* do before committing to it, or
for seeding Advanced mode from a VoxLab-equivalent starting point.

## Reading the dials back

`streamerx voxlab` prints the device's parameter values beside the model's
prediction. A mismatch means the channel is not in the state you think — most
often because Advanced is on, where the dials are inert.

One expected mismatch on a factory device: `CHANNEL{1}`–`{6}` ship with their
dials reading 0.6 but their parameters **not** expanded from 0.6, because those
dials have never been moved. Writing any dial resolves it.
