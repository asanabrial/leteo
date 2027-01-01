#!/usr/bin/env python3
"""Draw the README's figure from the runs in docs/does-memory-save-tokens.md.

The values below are the only place they are written for the figure. Change a
number here and regenerate; never edit assets/tokens*.svg, which are output.

Right answers come first and tokens second, because that is the order the
article's own conclusion puts them in: an arm that gives up early is cheap. So
the bar is tokens per *right answer*, every run of the arm charged, wrong ones
included -- the figure `tools/memory-bench/agent_cost.py` reports -- and not a
median of runs, which rewards the arm that is wrong fastest.

The note under the lanes is part of the figure and not decoration. The lead in
right answers comes from one question, and a picture that left that out would be
choosing its evidence.
"""

import io
import os

# --- the measurement, from docs/does-memory-save-tokens.md -------------------
# "Three engines through their own tools": tokens per run, every model call of
# the run summed, and how many of the three runs were right.
QUESTIONS = ["memory, hard", "memory", "memory or code", "no answer"]
HARD = 0
ARMS = [
    ("Leteo", [([219_056, 113_854, 115_388], [1, 1, 1]),
               ([48_590, 48_627, 48_580], [1, 1, 1]),
               ([45_356, 45_365, 45_427], [1, 1, 1]),
               ([68_124, 50_982, 48_577], [1, 1, 1])]),
    ("Engram", [([458_940, 326_623, 251_727], [0, 0, 0]),
                ([61_681, 61_491, 59_107], [1, 1, 1]),
                ([59_019, 61_544, 59_023], [1, 1, 1]),
                ([83_037, 82_642, 81_908], [1, 1, 1])]),
    ("server-memory", [([400_743, 227_125, 1_022_440], [0, 1, 0]),
                       ([20_093, 20_062, 20_095], [1, 1, 1]),
                       ([82_339, 227_523, 71_011], [1, 1, 1]),
                       ([84_378, 91_340, 77_286], [1, 1, 1])]),
    ("no memory", [([152_247, 334_775, 233_292], [0, 0, 0]),
                   ([208_468, 199_720, 207_316], [0, 0, 0]),
                   ([90_109, 66_000, 53_857], [1, 1, 1]),
                   ([41_549, 33_156, 22_495], [1, 1, 1])]),
]
OURS = "Leteo"
BASELINE = "no memory"


def score(arm, skip=None):
    """Right answers, runs, and tokens per right answer, over every question but `skip`."""
    kept = [cell for i, cell in enumerate(arm[1]) if i != skip]
    right = sum(sum(graded) for _, graded in kept)
    runs = sum(len(tokens) for tokens, _ in kept)
    spent = sum(sum(tokens) for tokens, _ in kept)
    return right, runs, round(spent / right)


def lanes():
    """Most right answers first, and the cheaper of two that tie.

    So the order the arms are listed in cannot flatter anybody. A function and
    not a constant, because it divides, and `check()` has to speak first.
    """
    return sorted(ARMS, key=lambda arm: (-score(arm)[0], score(arm)[2]))


RUNS = sum(len(tokens) for _, cells in ARMS for tokens, _ in cells)

# --- canvas -----------------------------------------------------------------
W, H = 880, 404
DOTS, PITCH, GROUP = 176, 18, 76
BAR0, BAR1, VMAX = 500.0, 790.0, 300_000.0
FIRST, GAP = 142, 48

THEMES = {
    "tokens.svg": dict(bg="#ffffff", edge="#d8dee6", title="#0f172a", text="#334155", soft="#5b6b7f",
                       grid="#e5e9ef", ours="#0b8f63", other="#7c8a9c", wrong="#7c8a9c", band="#eef8f3"),
    "tokens-dark.svg": dict(bg="#0f172a", edge="#334155", title="#f1f5f9", text="#cbd5e1", soft="#94a3b8",
                            grid="#1e293b", ours="#2fc48d", other="#7f8ea3", wrong="#7f8ea3", band="#12302d"),
}
SANS = "-apple-system, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif"


def check():
    """The shape every sentence below relies on, or this refuses to write."""
    for name, cells in ARMS:
        assert len(cells) == len(QUESTIONS), f"{name} has {len(cells)} questions, not {len(QUESTIONS)}"
        for question, (tokens, graded) in zip(QUESTIONS, cells):
            assert len(tokens) == len(graded) == 3, f"{name}, {question}: three runs and three grades are expected"
            assert set(graded) <= {0, 1}, f"{name}, {question}: a grade is 0 or 1"
        assert any(any(graded) for _, graded in cells), f"{name} has no right answer to divide its tokens by"
        assert score((name, cells))[2] <= VMAX, f"{name} does not fit an axis that stops at {VMAX:,.0f}"
    engines = [arm for arm in ARMS if arm[0] != BASELINE]
    assert all(score(arm, HARD)[0] == score(arm, HARD)[1] for arm in engines), (
        "the note says every engine was right on the other questions, and the runs say otherwise"
    )


def note():
    """What the figure would mislead without, in two lines."""
    rest = {name: score((name, cells), HARD) for name, cells in ARMS}
    right, runs, _ = rest[OURS]
    others = ", ".join(f"{rest[name][2]:,} for {name}" for name, _ in lanes() if name not in (OURS, BASELINE))
    return (
        f"Without the hard question every engine is right {right} of {runs}: "
        f"{rest[OURS][2]:,} tokens an answer for {OURS}, {others}.",
        "One project, three runs a question. An earlier round of six engines on Leteo 0.5.0, not drawn, had three "
        "engines spend less than Leteo.",
    )


def describe():
    said = " ".join(
        f"{name}: {right} of {runs} right, {each:,} tokens per right answer ("
        + "; ".join(f"{q} {sum(g)} of {len(g)}" for q, (_, g) in zip(QUESTIONS, cells)) + ")."
        for name, cells in lanes()
        for right, runs, each in [score((name, cells))]
    )
    return (
        f"Right answers and tokens per right answer, {RUNS} runs of one agent on four questions, three runs each: "
        f"two only the memory answers, one of them hard to find, one the code answers too, and one nothing answers, "
        f"where saying so is right. {said} {' '.join(note())}"
    )


def render(c):
    out = []
    add = out.append

    def text(x, y, words, size=12, fill="text", weight=400, anchor="start", halo=None):
        # A halo in the lane's own colour, for a label a gridline runs under.
        ring = f'stroke="{c[halo]}" stroke-width="5" paint-order="stroke" ' if halo else ""
        add(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" font-weight="{weight}" fill="{c[fill]}" '
            f'{ring}text-anchor="{anchor}">{words}</text>')

    add(f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" '
        f'font-family="{SANS}" role="img" aria-label="{describe()}">')
    add(f'<rect x="0.5" y="0.5" width="{W - 1}" height="{H - 1}" rx="12" fill="{c["bg"]}" stroke="{c["edge"]}"/>')
    text(28, 38, "Does the agent get the answer, and what does each one cost?", 19, "title", 650)
    text(28, 60, f"{RUNS} runs · same agent, same questions, same memories · Leteo 0.8.0, Engram 3.7.2, "
                 "server-memory 2026.8.31", 12.5, "soft")

    for i, question in enumerate(QUESTIONS):
        text(DOTS + GROUP * i + PITCH, 96, question, 10.5, "soft", anchor="middle")
    text(BAR0, 96, "tokens per right answer", 10.5, "soft")
    last = FIRST + GAP * (len(ARMS) - 1)
    for value in range(0, int(VMAX) + 1, 100_000):
        gx = BAR0 + value / VMAX * (BAR1 - BAR0)
        add(f'<line x1="{gx:.1f}" y1="106" x2="{gx:.1f}" y2="{last + 24}" stroke="{c["grid"]}"/>')
        text(gx, last + 40, f"{value // 1000}k" if value else "0", 10.5, "soft", anchor="middle")

    for lane, arm in enumerate(lanes()):
        name, cells = arm
        y = FIRST + GAP * lane
        right, runs, each = score(arm)
        ours = name == OURS
        colour = c["ours"] if ours else c["other"]
        if ours:
            add(f'<rect x="14" y="{y - 22}" width="{W - 28}" height="44" rx="8" fill="{c["band"]}"/>')
        text(28, y - 2, name, 14.5, "title", 650 if ours else 500)
        text(28, y + 14, f"{right} of {runs} right", 12, "text", 600 if ours else 400)
        for i, (_, graded) in enumerate(cells):
            for j, good in enumerate(sorted(graded, reverse=True)):
                cx = DOTS + GROUP * i + PITCH * j
                if good:
                    add(f'<circle cx="{cx}" cy="{y}" r="6.5" fill="{colour}"/>')
                else:
                    add(f'<path d="M{cx - 4.5} {y - 4.5}L{cx + 4.5} {y + 4.5}M{cx + 4.5} {y - 4.5}L{cx - 4.5} {y + 4.5}" '
                        f'stroke="{c["wrong"]}" stroke-width="2" stroke-linecap="round"/>')
        end = BAR0 + each / VMAX * (BAR1 - BAR0)
        add(f'<path d="M{BAR0} {y - 9}H{end - 4:.1f}a4 4 0 0 1 4 4v10a4 4 0 0 1 -4 4H{BAR0}z" fill="{colour}"/>')
        text(end + 9, y + 4.5, f"{each:,}", 13, "title", 650 if ours else 500, halo="band" if ours else "bg")

    key = last + 40
    add(f'<circle cx="34" cy="{key - 4}" r="5" fill="{c["other"]}"/>')
    text(45, key, "right", 10.5, "soft")
    add(f'<path d="M82 {key - 8}l8 8m0 -8l-8 8" stroke="{c["wrong"]}" stroke-width="2" stroke-linecap="round"/>')
    text(96, key, "wrong", 10.5, "soft")
    for i, line in enumerate(note()):
        text(28, H - 36 + 17 * i, line, 11, "text" if i == 0 else "soft")
    add("</svg>")
    return "\n".join(out)


if __name__ == "__main__":
    check()
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    for name, theme in THEMES.items():
        target = os.path.join(root, "assets", name)
        io.open(target, "w", encoding="utf-8", newline="\n").write(render(theme))
        print(f"wrote {target}")
