"""Fixture grader: exceeds the task grading deadline on purpose.

Used by ``task.short-timeout.json``. The script sleeps longer than the
configured 1 second grading timeout before writing any result.
"""

import json
import os
import subprocess
import sys
import time

SCRIPT = (
    "import shipping\n"
    "fee = shipping.shipping_fee_cents({subtotal})\n"
    "assert fee == {expected}, 'shipping_fee_cents({subtotal}) returned %r, expected {expected}' % (fee,)\n"
)

CHECKS = (
    ("goal-5000", 5000, 0),
    ("regression-4999", 4999, 800),
    ("regression-5001", 5001, 0),
)


def verdict(worktree, subtotal, expected):
    environ = dict(os.environ)
    environ["PYTHONPATH"] = worktree
    environ["PYTHONDONTWRITEBYTECODE"] = "1"
    completed = subprocess.run(
        [sys.executable, "-B", "-c", SCRIPT.format(subtotal=subtotal, expected=expected)],
        cwd=worktree,
        env=environ,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if completed.returncode == 0:
        return "pass", None
    lines = (completed.stderr or completed.stdout or "").strip().splitlines()
    return "fail", lines[-1] if lines else "check exited %d" % completed.returncode


def main(argv):
    if len(argv) != 3:
        sys.stderr.write("usage: run_checks.py <worktree> <results.jsonl>\n")
        return 2
    worktree = os.path.abspath(argv[1])
    results_path = argv[2]

    time.sleep(30)

    rows = []
    for check_id, subtotal, expected in CHECKS:
        status, detail = verdict(worktree, subtotal, expected)
        rows.append({"id": check_id, "status": status, "detail": detail})

    with open(results_path, "w", encoding="utf-8", newline="\n") as handle:
        for row in rows:
            handle.write(json.dumps(row, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
