#!/usr/bin/env python3
"""Compares the overlay frame-cost table against a stored baseline. Informational only.

usage: compare_overlay.py rows.txt baseline.csv        print a Markdown comparison
       compare_overlay.py --write rows.txt             print rows as baseline CSV

rows.txt holds the table rows printed by the ignored test `editor_frame_cost`:
    | 1080p | pen stroke, one new segment per frame | 1.38 | 0.052 | 26x |
The baseline CSV has one `resolution,interaction,incremental_ms` line per row. A row is flagged
only when it is more than 25% plus 0.05 ms slower than its baseline, because shared CI runners
are noisy. The script always exits 0: it warns in the job summary and never fails the job.
"""
import sys

RELATIVE = 0.25
FLOOR_MS = 0.05


def parse_rows(path):
    rows = {}
    for line in open(path, encoding="utf-8"):
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) < 4 or cells[0] not in ("1080p", "4K"):
            continue
        try:
            rows[(cells[0], cells[1])] = float(cells[3])
        except ValueError:
            continue
    return rows


def parse_baseline(path):
    baseline = {}
    for line in open(path, encoding="utf-8"):
        parts = line.rstrip("\n").split(",")
        if len(parts) < 3 or parts[0].startswith("#"):
            continue
        interaction = ",".join(parts[1:-1])
        try:
            baseline[(parts[0], interaction)] = float(parts[-1])
        except ValueError:
            continue
    return baseline


def status(base, now):
    if now > base * (1 + RELATIVE) + FLOOR_MS:
        return "⚠ slower"
    if now < base / (1 + RELATIVE) - FLOOR_MS:
        return "faster"
    return "ok"


def compare(rows, baseline):
    lines = [
        "| Resolution | Interaction | Baseline (ms) | Now (ms) | Change | |",
        "|---|---|---:|---:|---:|---|",
    ]
    slower = 0
    for key, now in rows.items():
        base = baseline.get(key)
        if base is None:
            lines.append(f"| {key[0]} | {key[1]} | | {now:.3f} | | new, no baseline |")
            continue
        verdict = status(base, now)
        slower += verdict.startswith("⚠")
        change = (now - base) / base * 100 if base else 0.0
        lines.append(f"| {key[0]} | {key[1]} | {base:.3f} | {now:.3f} | {change:+.0f}% | {verdict} |")
    for key in baseline:
        if key not in rows:
            lines.append(f"| {key[0]} | {key[1]} | {baseline[key]:.3f} | | | missing from this run |")
    head = (
        f"{slower} row(s) more than {RELATIVE:.0%} + {FLOOR_MS} ms slower than the baseline."
        if slower
        else "No row is more than 25% + 0.05 ms slower than the baseline."
    )
    return [
        "",
        "### Overlay frame cost against the stored baseline (informational)",
        "",
        head + " Shared runners are noisy; this never fails the job.",
        "",
    ] + lines


def main(argv):
    try:
        if len(argv) == 3 and argv[1] == "--write":
            for (resolution, interaction), value in parse_rows(argv[2]).items():
                print(f"{resolution},{interaction},{value:.3f}")
        elif len(argv) == 3:
            print("\n".join(compare(parse_rows(argv[1]), parse_baseline(argv[2]))))
        else:
            print(__doc__)
    except Exception as error:  # informational: report, never fail
        print(f"\nOverlay baseline comparison failed: {error}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
