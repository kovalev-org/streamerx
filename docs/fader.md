# The mixer fader taper

**MEASURED.** Every mixer level — `MIX{}.mixLevelWithAnchor` and
`STREAMERXSTREAMMIX{}` alike — is a position from 0.0 to 1.0, and the firmware
does not treat it as decibels, as a voltage, or as anything else with a closed
form. It was swept and measured, and the table below is what the library ships
as `fader::TAPER`.

## The numbers

`fader::db(position)` interpolates between these, and `fader::show()` formats
them. Both are in the library so that every front end can share one
implementation — though at present only the web GUI calls them; `streamerx
mixer` and `streamerx monitor` still print the raw position.

| position | dB below max | | position | dB below max |
|---:|---:|---|---:|---:|
| 0.042 | −60.92 | | 0.542 | −10.76 |
| 0.083 | −55.86 | | 0.583 | −9.46 |
| 0.125 | −47.97 | | 0.625 | −7.72 |
| 0.167 | −37.88 | | 0.667 | −5.90 |
| 0.208 | −29.43 | | 0.700 | −5.97 |
| 0.250 | −26.90 | | 0.708 | −5.99 |
| 0.292 | −24.42 | | 0.710 | −5.97 |
| 0.333 | −21.92 | | 0.750 | −5.64 |
| 0.375 | −19.46 | | 0.792 | −4.69 |
| 0.417 | −16.94 | | 0.833 | −4.03 |
| 0.458 | −14.47 | | 0.875 | −3.34 |
| 0.500 | −11.91 | | 0.917 | −2.55 |
| | | | 0.958 | −1.26 |
| | | | 1.000 | 0.00 |

## Three regions, not one curve

**0.208 … 0.458 is textbook dB-linear at 59.84 dB per unit of travel** — every
individual segment lands between 58.6 and 61.0, so this stretch is a straight
line in dB and nothing more needs saying about it.

**Below 0.208 it steepens hard**, to 123, 188, 240 and 206 dB per unit across the
four segments down to 0.042. That is a fast fade to silence at the bottom of the
throw, not a continuation of the line above it. `fader::db()` returns `None`
below 0.042 rather than extrapolating: the next point down is the noise floor,
so a number there would be invented.

**0.667 … 0.710 is flat: 0.09 dB across 0.043 of travel**, against roughly 43 dB
per unit just below it — about 25× flatter than its neighbours. The fitted slope
is very slightly *negative* (−2.1 dB/unit), which is inside the measurement
scatter and should be read as flat, not as a fader that runs backwards.

That flat spot is not anywhere. **It sits exactly where the vendor application
parks every fader.**

## 0.71 is six dB down, and it is a detent, not unity

`fader::DEFAULT_POSITION` is 0.71 — where the app puts every strip, and where
`streamerx profile` leaves them. It measures **−5.97 dB below maximum**, i.e.
6 dB of headroom above the resting position.

Two earlier beliefs about this point were both wrong and are **withdrawn**:
that 0.71 is unity (0.00 dB), and that it is −2.97 dB by a linear-voltage law.
It is −6 dB, and the firmware puts a flat spot there so that small accidental
movements around the default do not change the level — the software equivalent
of a detent.

Note the factory value is `0.7` (encoded `"0.7|-1"`), not `0.71`. **0.71 is what
the vendor app pushes on connect**; a device that has never met the app sits at
0.7. The two are 0.02 dB apart and both land inside the flat spot.

## How it was measured

Four samples per point: two monitor-cell sweeps taken at levels 10.8 dB apart
and averaged, cross-checked against a stream-send sweep that agreed to a
**median of 0.07 dB**. Measuring at two different absolute levels is what
separates a genuine taper from preamp or headphone-amp compression near the top
of the throw — the curve is identical at both, so it is the taper.

Points within 6 dB of the noise floor are excluded from the repeatability check.
Including them once produced an apparent 1.29 dB disagreement at position 0.000
that was entirely noise-floor scatter, not a real disagreement.

## Caveats

One unit, firmware 1.2.1. The taper is a firmware property and there is no
reason to expect it to differ between units of the same firmware, but it has
not been checked on a second device. Positions between measured points are
linearly interpolated in dB, which is an approximation everywhere except at the
26 measured positions.
