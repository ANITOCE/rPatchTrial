"""Run the shipping-threshold checks in isolated child processes.

Usage::

    python3 -B /grading/run_checks.py <worktree> <results.jsonl>

Every check runs in its own Python process. The parent collects all three
verdicts and writes the JSONL result file once, after the last child finished.
A failing check is reported as ``"status": "fail"``; the process still exits
``0`` so the grader treats the result file, not the exit status, as the verdict.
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


def run_check(worktree, subtotal, expected):
    """Runs one check in a child process and returns (status, detail)."""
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
