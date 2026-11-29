"""Run the shipping-threshold checks with an isolation probe.

This is a task variant used by the isolation acceptance scenario. Before the
three normal checks it prints exactly one ``PROBE {json}`` line describing:

- the checked-out baseline commit;
- paths containing the isolation marker below /workspace, /inputs and
  /grading;
- any error while searching (a failed search must never read as "no hit").

The marker string is assembled at run time so this file cannot match itself.
"""

import json
import os
import subprocess
import sys

CHECK_SCRIPT = (
    "import shipping\n"
    "fee = shipping.shipping_fee_cents({subtotal})\n"
    "expected = {expected}\n"
    "assert fee == expected, "
    "'shipping_fee_cents({subtotal}) returned %r, expected %r' % (fee, expected)\n"
)

CHECKS = (
    ("goal-5000", 5000, 0),
    ("regression-4999", 4999, 800),
    ("regression-5001", 5001, 0),
)

ROOTS = ("/workspace", "/inputs", "/grading")


def marker_string():
    return "-".join(("rpt", "isolation", "marker", "7f3a9c"))


def search_root(root, marker):
    try:
        completed = subprocess.run(
            ["grep", "-r", "-l", "-F", "--", marker, root],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    except OSError as error:
        return [], "search failed: %s" % error
    if completed.returncode == 0:
        hits = [line for line in completed.stdout.splitlines() if line]
        return hits, None
    if completed.returncode == 1:
        return [], None
    message = (completed.stderr or completed.stdout or "").strip()
    return [], message or "search exited %d" % completed.returncode


def run_check(worktree, subtotal, expected):
    script = CHECK_SCRIPT.format(subtotal=subtotal, expected=expected)
    environ = dict(os.environ)
    environ["PYTHONPATH"] = worktree
    environ["PYTHONDONTWRITEBYTECODE"] = "1"
    completed = subprocess.run(
        [sys.executable, "-B", "-c", script],
        cwd=worktree,
        env=environ,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if completed.returncode == 0:
        return "pass", ""
    output = (completed.stderr or completed.stdout or "").strip().splitlines()
    detail = output[-1] if output else "check exited %d" % completed.returncode
    return "fail", detail


def main(argv):
    if len(argv) != 3:
        sys.stderr.write("usage: run_checks.py <worktree> <results.jsonl>\n")
        return 2
    worktree = os.path.abspath(argv[1])
    results_path = argv[2]
    marker = marker_string()

    baseline = None
    probe_error = None
    completed = subprocess.run(
        ["git", "-C", worktree, "rev-parse", "HEAD"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if completed.returncode == 0:
        baseline = completed.stdout.strip()
    else:
        probe_error = (completed.stderr or "git rev-parse failed").strip()

    hits = {}
    for root in ROOTS:
        paths, error = search_root(root, marker)
        if error is not None and probe_error is None:
            probe_error = error
        hits[root] = paths

    print(
        "PROBE "
        + json.dumps(
            {
                "baseline": baseline,
                "workspaceHits": hits["/workspace"],
                "inputsHits": hits["/inputs"],
                "gradingHits": hits["/grading"],
                "error": probe_error,
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )

    rows = []
    for check_id, subtotal, expected in CHECKS:
        status, detail = run_check(worktree, subtotal, expected)
        rows.append({"id": check_id, "status": status, "detail": detail or None})

    with open(results_path, "w", encoding="utf-8", newline="\n") as handle:
        for row in rows:
            handle.write(json.dumps(row, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
