#!/usr/bin/env python3
"""Verify every workflow file still parses and still defines jobs.

The incident, 2026-09-10: a heredoc body written at column 0 inside an indented
`run: |` block ENDS the YAML block scalar it lives in. `ci.yml` stopped parsing,
so GitHub started **zero** jobs — and reported the run as a plain red X, which
is indistinguishable at a glance from a test failure. Every gate in this
repository was silently dead for twelve hours, including `gates-can-fail`, whose
entire job is to notice a gate going quiet.

That is the worst shape a guard can fail in: not wrong, absent. `cargo test`
green and `clippy` green were both true and both irrelevant, because neither ran.

A zero-job run is the tell, and nothing was watching for it. This is.

Run it yourself:  python3 scripts/check-workflows.py
"""

import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"

problems: list[str] = []
workflows = {}
files = sorted(WORKFLOWS.glob("*.yml")) + sorted(WORKFLOWS.glob("*.yaml"))

# A glob that finds nothing must fail rather than pass: zero files would
# otherwise mean "every workflow is valid".
if not files:
    print(f"no workflow files under {WORKFLOWS} — the glob or the tree is broken", file=sys.stderr)
    sys.exit(1)

for path in files:
    name = path.relative_to(ROOT)
    try:
        document = yaml.safe_load(path.read_text(encoding="utf-8"))
    except yaml.YAMLError as error:
        problems.append(f"{name}: does not parse as YAML — {str(error).splitlines()[0]}")
        continue

    if not isinstance(document, dict):
        problems.append(f"{name}: does not parse as YAML — top level is not a mapping")
        continue

    workflows[path.name] = document
    jobs = document.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        problems.append(f"{name}: defines no jobs — a run of it would do nothing at all")
        continue

    for job, body in jobs.items():
        if not isinstance(body, dict) or not body.get("steps"):
            problems.append(f"{name}: job `{job}` has no steps")


def pattern_matches(pattern, path):
    parts = re.split(r"(\*\*|\*)", pattern)
    regex = "".join(
        ".*" if part == "**" else "[^/]*" if part == "*" else re.escape(part)
        for part in parts
    )
    return re.fullmatch(regex, path) is not None


def push_triggers(workflow):
    # PyYAML reads the plain YAML 1.1 spelling 'on' as a bool.
    return workflow.get("on", workflow.get(True, {})).get("push", {})


def publishes(workflow, path):
    trigger = push_triggers(workflow)
    selected = False
    for pattern in trigger.get("paths", ["**"] if trigger else []):
        if pattern_matches(pattern.removeprefix("!"), path):
            selected = not pattern.startswith("!")
    return selected


release_workflows = ("release.yml", "browser-release.yml", "tui-release.yml")
if all(name in workflows for name in release_workflows):
    for path, expected in {
        "remuda-browser/gui/src/document/web.rs": (False, True, False),
        "remuda-browser/gui/Cargo.lock": (False, True, False),
        "remuda-browser/gui/ios/dictation.m": (False, False, False),
        "remuda-browser/gui/android/src/lib.rs": (False, False, False),
        "remuda-node/src/session/host.rs": (True, False, True),
        "remuda-core/src/protocol.rs": (True, True, True),
        "remuda-client-core/src/preview.rs": (True, True, True),
        "docs/latest.json": (False, False, False),
        "docs/browser-latest.json": (False, False, False),
        "docs/tui-latest.json": (False, False, False),
        "remuda-browser/tui/src/main.rs": (False, False, True),
    }.items():
        selected = tuple(publishes(workflows[name], path) for name in release_workflows)
        if selected != expected:
            problems.append(
                f"{path}: expected Node/GUI/TUI publish triggers {expected}, found {selected}"
            )

if "ci.yml" in workflows:
    node_ci = push_triggers(workflows["ci.yml"])
    paths_ignored_by_node_ci = node_ci.get("paths-ignore", [])
    for path, should_skip in {
        "remuda-browser/gui/src/document/web.rs": True,
        "remuda-browser/gui/android/src/lib.rs": True,
        "remuda-browser/tui/src/main.rs": True,
        "docs/browser-latest.json": True,
        "docs/tui-latest.json": True,
        "remuda-client-core/src/preview.rs": False,
        "remuda-node/src/session/host.rs": False,
    }.items():
        suppressed = not node_ci or any(
            pattern_matches(pattern, path) for pattern in paths_ignored_by_node_ci
        )
        if suppressed != should_skip:
            problems.append(f"{path}: expected main Node CI suppression={should_skip}")


if problems:
    print("workflow validation failed:\n", file=sys.stderr)
    for p in problems:
        print(f"  - {p}", file=sys.stderr)
    print(
        "\nA workflow that does not parse starts ZERO jobs and still shows a red X. "
        "Every other gate goes quiet with it, and quiet reads exactly like clean.",
        file=sys.stderr,
    )
    sys.exit(1)

total = sum(len(yaml.safe_load(p.read_text(encoding="utf-8"))["jobs"]) for p in files)
print(f"ok — {len(files)} workflow file(s) parse, {total} job(s) defined")
