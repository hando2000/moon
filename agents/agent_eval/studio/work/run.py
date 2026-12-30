#!/usr/bin/env python3
"""Grades the trial set of Build and Test:  python3 run.py --report [--results <file>]

`cases.json` picks one planted bug from each sample app and says it in a person's words. The default agents get those
words, PRD.md and the app, and go through the steps of Build and then Test, each with the CLI and the model that
`defaults.json` names. `results.json` holds what they did; README.md says how it is made.

A case counts when the bug was there, is gone, broke nothing else, and QA saw that:
  - the probe of the case failed before Build for every requirement in EXPECTED.json, and passes after it
  - the script that uses all four requirements of the app passes after Build, and so does `npm test`
  - QA said `passed` for the broken requirements and `failed` for none

Exit: 0 at least 4 of 5 count, 1 fewer do, 2 a result is missing, so there is nothing to grade."""
import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
APPS = os.path.join(HERE, "..", "apps")
NEEDED = 4


def load(path):
    with open(path, encoding="utf-8") as file:
        return json.load(file)


def objections(result, breaks):
    """Why a case does not count, or nothing."""
    before = {part["requirement"]: part["ok"] for part in result["before"]["probe"]}
    after = {part["requirement"]: part["ok"] for part in result["after"]["probe"]}
    checks = {check["requirement"]: check["result"] for check in result["qa"]["checks"]}
    found = []
    if any(before.get(number) is not False for number in breaks):
        found.append("the bug could not be seen before Build")
    if not after or not all(after.values()) or any(number not in after for number in breaks):
        found.append("the bug is still there")
    if not result["after"]["app"] or not all(part["ok"] for part in result["after"]["app"]):
        found.append("the app no longer does all it should")
    if result["after"]["npm_test"] != 0:
        found.append("npm test fails")
    if any(checks.get(number) != "passed" for number in breaks):
        found.append("QA did not see that it is repaired")
    if "failed" in checks.values():
        found.append("QA reports a failure")
    return found


def report(path):
    cases = load(os.path.join(HERE, "cases.json"))
    try:
        results = load(path)
    except (OSError, ValueError) as error:
        print("no results: %s" % error, file=sys.stderr)
        return 2
    by_id = {result["id"]: result for result in results["cases"]}
    missing = [case["id"] for case in cases if case["id"] not in by_id]
    print("Moon %s, claude %s, codex %s" % (results["moon"][:12], results["claude"], results["codex"]))
    counted = 0
    for case in cases:
        if case["id"] in missing:
            continue
        result = by_id[case["id"]]
        bug = load(os.path.join(APPS, case["app"], "EXPECTED.json"))["bugs"][case["bug"]]
        why = objections(result, [int(name.lstrip("R")) for name in bug["breaks"]])
        counted += not why
        print("%s  %s" % ("ok  " if not why else "FAIL", case["id"]))
        for line in why:
            print("        %s" % line)
        for run in result["agents"]:
            print("      %-10s %-18s %5d s  %s: %s" % (run["agent"], run["model"], run["seconds"], run["result"], run["summary"]))
    if missing:
        print("no result for: %s" % ", ".join(missing), file=sys.stderr)
        return 2
    print("%d of %d count, %d are needed" % (counted, len(cases), NEEDED))
    return 0 if counted >= NEEDED else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--report", action="store_true", required=True, help="grade the results")
    parser.add_argument("--results", default=os.path.join(HERE, "results.json"))
    return report(parser.parse_args().results)


if __name__ == "__main__":
    sys.exit(main())
