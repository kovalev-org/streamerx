# Addressing: a row is a position in document order

This is the part that is easy to get wrong, and the device will not tell you
that you got it wrong. It accepts the write, returns the value you sent, and
changes something you did not mean to change.

## The rule

> **Row *n* of a table is the *n*th child of that type, in document order.**

Write it as `TYPE{n}`:

    streamerx set 'STREAMERXSTREAMMIX{4}' streammixmixLevel d:0.0   # do this
    streamerx set 196 streammixmixLevel d:0.0                       # not this

Nothing is skipped and nothing is excluded. A table is simply *every* child of
its type. It is often **split across several runs of siblings** rather than
sitting in one contiguous block — on one real tree `MIX`'s 120 rows are raw
index 49 plus 74–192 — and rows are counted straight through, never spanned.

`TYPE[n]` is accepted as a synonym. The two spellings once meant different
rules; they now name the same node. Write `{n}`.

## Why raw indices are wrong

Raw child indices are **session-scoped**. The tree gains and loses children
between sessions, and every index after the change shifts. An index that worked
an hour ago silently points at a different node now.

Quote a raw index only as dated evidence — "raw 196 in a 233-child tree" — never
as an address to reuse. Re-derive rows in the session you are about to write in.

## Check the table widths, not the child count

Root child counts of **221, 222, 233 and 240** have all been observed on a single
device. The count by itself tells you nothing useful. What matters is whether any
*table* has changed width.

| | the extra children are | do rows move? |
|---|---|---|
| 221 | the factory tree | — |
| 221 → 233 | duplicate copies of auxiliary singletons the vendor app inserts — `BUILD`, `CURRENTSHOW`, `SHOWS`, `SIPADVANCED`, `SIPPHONEBOOKARRAY` and similar, all features of larger RØDECaster models that a Streamer X does not have | **no.** Not one is a row of any addressed table, and they land past the end of every table. Every row keeps its number. |
| 233 → 240 | one extra row in each of seven tables | **yes**, and this is the state to power-cycle away |

So a tree that passes the width check is a tree you can address, whatever its
child count. The library checks for you:

| | |
|---|---|
| `Node::EXPECTED_ROWS` | the factory row count for each table |
| `Node::table_anomaly()` | `(found, expected)` for any table whose width has moved |

`streamerx map` runs the check and prints the result. If it flags anything,
power-cycle the device before writing.

The factory widths:

    MIX                  120        CHANNEL               10
    STREAMERXSTREAMMIX    12        MIXMINUSES            10
    INPUTSOURCE           12        EFFECTS_PARAMETERS    11
    SOUNDPADS              1        SIPCALLSLOTS           3

One trap in the 240-shaped tree deserves naming: `SOUNDPADS` gains a row, and
row 0 there is an **empty node**, so `SOUNDPADS{0}/PAD{5}` resolves into nothing
rather than failing.

## Prefer the resolved commands

Channel numbers and `inputId`s are stable. Raw indices are not. Where a
subcommand exists, use it and let the library resolve the row:

    streamerx mixer                  the table, resolved
    streamerx monitor <inputId>      a strip's monitor fader
    streamerx stream <channel>       a strip's stream send

## The `MIX` grid

`MIX` is 120 rows: **12 inputs × 10 columns**, addressed as
`MIX{inputId * 10 + column}`.

Only **column 0** does anything on this hardware — it is the headphone monitor
bus. Columns 1–9 are inert, measured one at a time against a live signal: about
90 dB of range on column 0 and nothing outside it. The grid is a larger
RØDECaster's ten output buses, of which a Streamer X wires exactly one.

Before touching a monitor fader, read the link-gate section of
**[hazards.md](hazards.md)**. `mixLink` is `true` from the factory on all 120
rows, and in that state the firmware **ignores the entire `MIX` cell** while
still accepting and returning your writes.
