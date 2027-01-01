#!/usr/bin/env python3
"""Draw the README's figure from the runs in docs/does-memory-save-tokens.md.

The values below are the only place they are written for the figure. Change a
number here and regenerate; never edit assets/tokens*.svg, which are output.

Two halves, because one number hides the other. The upper half is every question
together: how many runs were right, the tokens a run took on average, and the
tokens per *right answer*, which charges the wrong runs too -- the figure
`tools/memory-bench/agent_cost.py` reports. The average alone rewards the arm
that gives up early, and the cost per right answer alone hides what a question
costs.

The lower half is each question by itself, with the cheapest arm that was right
every time marked, whichever it is. Leteo is not the cheapest in all four, and
a picture that showed only the totals would be choosing its evidence.
"""

import io
import os

# --- the measurement, from docs/does-memory-save-tokens.md -------------------
# "Three engines through their own tools": tokens per run, every model call of
# the run summed, and how many of the three runs were right.
QUESTIONS = ["only in memory, hard", "only in memory", "also in the code", "no answer exists"]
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


def average(arm):
    """Mean tokens of a run, right or wrong, over every question."""
    runs = [spent for tokens, _ in arm[1] for spent in tokens]
    return round(sum(runs) / len(runs))


def cell_average(arm, question):
    tokens, _ = arm[1][question]
    return round(sum(tokens) / len(tokens))


def cheapest(question):
    """The arm that spent least among those right in every run of a question."""
    reliable = [arm for arm in ARMS if all(arm[1][question][1])]
    return min(reliable, key=lambda arm: cell_average(arm, question))[0]


def lanes():
    """Most right answers first, and the cheaper of two that tie.

    So the order the arms are listed in cannot flatter anybody. A function and
    not a constant, because it divides, and `check()` has to speak first.
    """
    return sorted(ARMS, key=lambda arm: (-score(arm)[0], score(arm)[2]))


RUNS = sum(len(tokens) for _, cells in ARMS for tokens, _ in cells)

# --- canvas -----------------------------------------------------------------
W, H = 880, 546
AVERAGE, EACH, WIDE, VMAX = 250.0, 560.0, 200.0, 300_000.0
FIRST, GAP = 134, 40
PANEL, PITCH, NARROW = 166.0, 177.0, 92.0
SECOND, TIGHT = 384, 30
SHORTEST = 5.0  # a bar any shorter would lose its rounded end

THEMES = {
    "tokens.svg": dict(bg="#ffffff", edge="#d8dee6", title="#0f172a", text="#334155", soft="#5b6b7f",
                       grid="#e5e9ef", ours="#0b8f63", other="#7c8a9c", band="#eef8f3"),
    "tokens-dark.svg": dict(bg="#0f172a", edge="#334155", title="#f1f5f9", text="#cbd5e1", soft="#94a3b8",
                            grid="#1e293b", ours="#2fc48d", other="#7f8ea3", band="#12302d"),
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
        assert max(average((name, cells)), score((name, cells))[2]) <= VMAX, (
            f"{name} does not fit an axis that stops at {VMAX:,.0f}"
        )
    for i, question in enumerate(QUESTIONS):
        assert any(all(cells[i][1]) for _, cells in ARMS), f"no arm is right every time on {question}"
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
        "Long conversations were not measured. An earlier round of six engines on Leteo 0.5.0, not drawn, had three "
        "engines spend less than Leteo.",
    )


def describe():
    said = " ".join(
        f"{name}: {right} of {runs} right, {average((name, cells)):,} tokens a question on average, "
        f"{each:,} tokens per right answer."
        for name, cells in lanes()
        for right, runs, each in [score((name, cells))]
    )
    split = " ".join(
        f"{question}: " + ", ".join(
            f"{arm[0]} {cell_average(arm, i):,} ({sum(arm[1][i][1])} of {len(arm[1][i][1])} right)" for arm in lanes()
        ) + f"; cheapest that was always right, {cheapest(i)}."
        for i, question in enumerate(QUESTIONS)
    )
    return (
        f"Right answers and tokens, {RUNS} runs of one agent, each a short conversation with one of four questions, three runs each: two only the memory "
        f"answers, one of them hard to find, one the code answers too, and one nothing answers, where saying so is "
        f"right. {said} Average tokens by question. {split} {' '.join(note())}"
    )


def render(c):
    out = []
    add = out.append

    def text(x, y, words, size=12, fill="text", weight=400):
        add(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" font-weight="{weight}" fill="{c[fill]}">'
            f'{words}</text>')

    def bar(x, y, length, height, colour, hollow=False):
        length = max(length, SHORTEST)
        shape = (f'M{x} {y - height / 2}H{x + length - 3:.1f}a3 3 0 0 1 3 3v{height - 6}'
                 f'a3 3 0 0 1 -3 3H{x}z')
        paint = f'fill="none" stroke="{colour}" stroke-width="1.5"' if hollow else f'fill="{colour}"'
        add(f'<path d="{shape}" {paint}/>')

    order = lanes()
    add(f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" '
        f'font-family="{SANS}" role="img" aria-label="{describe()}">')
    add(f'<rect x="0.5" y="0.5" width="{W - 1}" height="{H - 1}" rx="12" fill="{c["bg"]}" stroke="{c["edge"]}"/>')
    text(28, 38, "Does the agent get the answer, and what does it cost?", 19, "title", 650)
    text(28, 60, f"{RUNS} short conversations of one question · same agent and memories · Leteo 0.8.0, Engram 3.7.2, "
                 "server-memory 2026.8.31", 12.5, "soft")

    text(28, 96, "All four questions", 13, "title", 650)
    text(AVERAGE, 96, "average tokens per question", 11.5, "soft")
    text(EACH, 96, "tokens per right answer", 11.5, "soft")
    for lane, arm in enumerate(order):
        y = FIRST + GAP * lane
        right, runs, each = score(arm)
        ours = arm[0] == OURS
        colour, weight = (c["ours"], 650) if ours else (c["other"], 500)
        if ours:
            add(f'<rect x="14" y="{y - 19}" width="{W - 28}" height="38" rx="8" fill="{c["band"]}"/>')
        text(28, y - 1, arm[0], 14, "title", weight)
        text(28, y + 14, f"{right} of {runs} right", 11.5, "text", 600 if ours else 400)
        for x, value in ((AVERAGE, average(arm)), (EACH, each)):
            length = value / VMAX * WIDE
            bar(x, y, length, 16, colour)
            text(x + length + 8, y + 4.5, f"{value:,}", 13, "title", weight)

    rule = FIRST + GAP * (len(order) - 1) + 38
    add(f'<line x1="28" y1="{rule}" x2="{W - 28}" y2="{rule}" stroke="{c["grid"]}"/>')
    text(28, rule + 28, "Question by question", 13, "title", 650)
    text(PANEL + 22, rule + 28, "average tokens, each on its own scale · ★ cheapest that was right every time · "
         "hollow: not right every time", 11.5, "soft")
    for lane, arm in enumerate(order):
        ours = arm[0] == OURS
        text(28, SECOND + TIGHT * lane + 4.5, arm[0], 13, "title", 650 if ours else 500)
    for i, question in enumerate(QUESTIONS):
        x = PANEL + PITCH * i
        text(x, SECOND - 24, question, 12, "text", 600)
        most = max(cell_average(arm, i) for arm in order)
        for lane, arm in enumerate(order):
            y = SECOND + TIGHT * lane
            graded = arm[1][i][1]
            value = cell_average(arm, i)
            best = arm[0] == cheapest(i)
            length = value / most * NARROW
            bar(x, y, length, 12, c["ours"] if arm[0] == OURS else c["other"], hollow=not all(graded))
            said = f"{value / 1000:.0f}k" + (" ★" if best else "")
            text(x + max(length, SHORTEST) + 6, y + 4.5, said, 12, "title", 700 if best else 400)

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
