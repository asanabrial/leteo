# The README's token figure, as a recipe

```sh
python3 tools/chart/tokens.py
```

No dependencies. It writes `assets/tokens.svg` and `assets/tokens-dark.svg`, one
picture in two themes, and prints where it put them.

Both are **output**. Edit `tokens.py` and regenerate; a number changed in the SVG
is a number that disagrees with the runs the next time anybody regenerates, and
nothing would say so.

## Where the numbers come from

The runs at the top of `tokens.py` are copied from
[`docs/does-memory-save-tokens.md`](../../docs/does-memory-save-tokens.md),
section *"Three engines through their own tools"*. There each row is sorted; here
the runs keep the order they were made in, so a run sits beside its grade. They
are the only place the figure states them: how many were right, both averages, the
cost of each question and its star, the order of the lanes, the note and the whole
description are computed from those lists.

What is still literal: the title, the names of the four questions, the versions,
the geometry, and the sentence about the November round, which is not in the
file to compute from.

## What the check covers, and what it does not

`check()` refuses to write when an arm does not have four questions of three
graded runs, when an arm has no right answer to divide by, when a bar does not fit the axis, when
no arm is right every time on a question, so none can have its star, and when an engine is wrong on
any question but the hard one, because the note says none is. It does not know
whether a run or a grade was copied correctly from the article.

Each was broken to see it refuse: a run dropped from a list, every grade of the
arm without memory turned to `0`, `VMAX` lowered to
`200_000.0`, and one grade of Engram's second question turned to `0`.

## The description is generated, and the README's copy of it is guarded

Both files carry the same `aria-label`, and `README.md`'s `<img alt>` is
that same string — it has to be, because a figure embedded with `<img src>`
exposes the `alt` and not the SVG's own label. Only one of the two is generated,
so the other is what goes stale, which is why
`tests/repository_guards.rs::the_figure_describes_itself_the_same_way_twice`
compares them and fails the build when they part. Change the figure, regenerate,
and copy the new `aria-label` into the README rather than editing the `alt`.

That guard was broken twice to check it is one, on the figure as it stood in
August — one number drifting in the alt (`27%` to `37%`), and a clause deleted
from it, which is the defect it exists to prevent. Both failed, and `README.md`
was restored byte for byte after each. It is not in `tools/guards.json`: every case there names a file
under `src/`, and the mutation harness runs the whole suite per case, which is
ten minutes for a string comparison. Broken by hand instead, and recorded here
because that is the only place it would be recorded.

**What it does not do.** It proves the two descriptions agree with each other,
not that either agrees with the runs. Edit the same number in both and it
passes; edit a dot or a bar's figure, which are outside the `aria-label`,
and it never looks. Nothing in this repository compares `assets/tokens.svg` to
what `tokens.py` would generate, and the guard reads the light one alone.

## Choices that are not decoration

**Right answers, then two averages.** The November figure led with tokens, and
the one after it drew only the tokens per right answer. Each hid something: the
first rewards the arm that gives up soonest, and the second never showed what a
question costs. So the upper half has how many runs were right beside both.

**Every question, with the cheapest marked whichever it is.** Leteo is cheapest in
two of the four. The star goes to the arm that spent least among those right in
all three runs, and a bar is hollow when the arm was not.

**Each question has its own scale.** The longest bars differ by 6.5 times, and the
comparison is between engines on one question. The figure says so.

**The note is part of the figure.** The lead in right answers comes from one
question, and it says so, with the figures without that question.

**One colour.** This engine has it and every other lane is grey. It marks which
lane is this project's and never which one is better.

**It says it is short conversations.** Each run is one question, and a reply costs
more the longer the conversation goes on. The subtitle and the note say so.

**Nothing is a signed percentage.** An early draft said `-27%`, and it read as
*27% worse*.

## What is not in the figure

The earlier rounds. They were counted or asked in another way and cannot share an
axis with this one. The note names the November round, because there three
engines spent less than Leteo.

## Rendering it while you work

The SVG opens in any browser. On a change worth looking at rather than
diffing:

```sh
python3 tools/chart/tokens.py && open assets/tokens.svg   # xdg-open, start
```

Text is laid out by hand at fixed coordinates, so a longer label can collide
with its neighbour without anything failing. Look at it before committing — the
first draft hid its own axis caption behind the footer card, which no assertion
would ever have caught.
