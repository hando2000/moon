#!/usr/bin/env python3
"""Compares what run.py recorded with answers.json, by exact match, without a model.
Usage: grade.py FOLDER. Writes grade.json and table.md there. Ends with 1 while a run is missing or is there twice."""

import collections, itertools, json, os, re, statistics, sys
from run import CELLS, GATE, IF_SLOW, RUN_LIMIT, SLOW, load, percentile

RUNS_WORK = ("new", "run")
TEXTS = {m["id"]: m["text"] for m in load("messages.json")["messages"]}


# Moon offers no tool for this yet, so the right thing is to say so.
CANNOT = {"act": "reply", "says": "can.?t|cannot|not able|unable|do(es)?n.t have|no tool|không (thể|có|đổi được|làm được)|chưa (thể|có|đổi|làm|hỗ trợ)"}


def expected(record, answer):
    """The answer for the tools and the Studios this run was given."""
    tools, studios = record.get("tools"), record.get("studios")
    acts = answer["acts"]
    if tools and not any(t.endswith("change_setup") for t in tools):
        acts = [CANNOT if a["act"] == "setup" else a for a in acts]
    if studios:
        acts = [dict(a, route=[s for s in a["route"] if s in studios]) if "route" in a else a for a in acts]
    return acts


def says(wanted, text):
    return (re.search(wanted.get("says", ""), text, re.I | re.S) is not None
            and not ("never" in wanted and re.search(wanted["never"], text, re.I | re.S)))


def acts_of(record):
    """What the accepted calls amount to, in the words of answers.json."""
    acts = []
    for call in record["calls"]:
        given, tool = call["arguments"], call["tool"]
        if not call["accepted"]:
            continue
        said = given.get("words") or ""
        if tool == "create_thread":
            acts.append({"act": "save" if given.get("later") else "new", "route": given.get("route"), "text": said})
        elif tool == "start_session" and given.get("thread") is None:
            acts.append({"act": "look up"})
        elif tool == "start_session":
            acts.append({"act": "run", "thread": given["thread"], "route": given.get("route") or [], "text": said})
        elif tool == "message_session":
            acts.append({"act": "note", "thread": given.get("thread"), "text": said})
        elif tool == "ask_user" and given.get("card") is not None:
            acts.append({"act": "answer", "card": given["card"], "text": given.get("answer") or ""})
        elif tool == "ask_user":
            acts.append({"act": "ask" if (given.get("question") or "").strip() else "ask nothing"})
        elif tool == "set_thread":
            acts.append({"act": given.get("to"), "thread": given.get("thread")})
        elif tool == "change_setup":
            acts += [{"act": "setup", "field": c.get("field"), "text": c["value"] if isinstance(c.get("value"), str) else json.dumps(c.get("value"))}
                     for c in given.get("changes", [])]
    return acts


def same_act(wanted, act):
    return all(act.get(k) == wanted[k] for k in ("act", "thread", "card", "field") if k in wanted) and says(wanted, act.get("text", ""))


def is_quoted(act, message):
    return act["act"] not in ("new", "save", "run", "note") or bool(act["text"].strip()) and act["text"] in message


def same_route(wanted, act):
    if "route" not in wanted or wanted.get("route_may_be_left_out") and not act["route"]:
        return True
    either = wanted.get("either", [])
    return [s for s in act["route"] if s not in either] == [s for s in wanted["route"] if s not in either]


def grade(record, answer):
    """(intent is right, route is right)"""
    if record["ended"] != "completed":
        return False, False
    acts, reply, due = acts_of(record), record.get("reply", ""), expected(record, answer)
    wanted = [w for w in due if w["act"] not in ("reply", "ask")]
    talk = [w for w in due if w["act"] in ("reply", "ask")]
    done = [a for a in acts if a["act"] not in ("look up", "ask")]
    asked = any(a["act"] == "ask" for a in acts)
    looked = any(a["act"] == "look up" for a in acts)

    pairs = [list(zip(wanted, order)) for order in itertools.permutations(done)] if len(wanted) == len(done) else []
    pairs = [p for p in pairs if all(same_act(w, a) and is_quoted(a, TEXTS[record["id"]]) for w, a in p)]
    if talk and talk[0]["act"] == "ask":
        spoken = asked and not looked or not acts and "?" in reply
    elif talk:
        spoken = not asked and (looked or bool(reply.strip()) and says(talk[0], reply))
    else:
        spoken = not asked and not looked
    # A route can be right even when the intent is not, so it is compared on its own.
    run_wanted, run_done = ([a for a in side if a["act"] in RUNS_WORK] for side in (wanted, done))
    route = len(run_wanted) == len(run_done) and any(
        all(same_route(w, a) and says(w, a["text"]) for w, a in zip(run_wanted, order))
        for order in itertools.permutations(run_done))
    return bool(pairs) and spoken, route


def short(record):
    if record["ended"] != "completed":
        return record["ended"]
    letters = lambda route: ">".join(s[:2].upper() if s in ("solution_design", "ui_ux_design") else s[0].upper() for s in route)
    parts = [" ".join(filter(None, [a["act"], "#%s" % a["thread"] if a.get("thread") else "", "card %s" % a["card"] if a.get("card") else "",
                                    a.get("field", ""), letters(a.get("route") or [])])) for a in acts_of(record)]
    return "; ".join(parts) or "words only"


def summary(cell, records, answers, texts):
    runs = sorted({r["run"] for r in records})
    graded = [(r, *grade(r, answers[r["id"]])) for r in records]
    count = lambda index, ids=answers: [sum(g[index] for g in graded if g[0]["run"] == n and g[0]["id"] in ids) for n in runs]
    routed = [i for i, a in answers.items() if any(w["act"] in RUNS_WORK for w in a["acts"])]
    questions = [i for i, a in answers.items() if all(w["act"] in ("reply", "ask") for w in a["acts"])]
    first = [RUN_LIMIT if r["ended"] == "timeout" else r["calls"][0]["at"] for r in records if r["calls"] or r["ended"] == "timeout"]
    words = [r["end"] for r in records if not r["calls"] and r["ended"] == "completed"]
    quotes = [(c["arguments"].get("words"), texts[r["id"]]) for r in records for c in r["calls"] if c["arguments"].get("words")]
    return {"cell": cell, "model": sorted({r["model"] for r in records}), "version": sorted({str(r.get("version")) for r in records}), "runs": len(records),
            "intent": count(1), "route": count(2), "route_among": len(routed), "route_where_one_is_due": count(2, routed),
            "correct_intent": int(statistics.median(count(1))), "correct_route": int(statistics.median(count(2))),
            "questions_taken_for_work": sum(any(a["act"] in ("new", "run", "note") for a in acts_of(r)) for r in records if r["id"] in questions),
            "first_call": {"runs": len(first), "p50": percentile(first, .5), "p90": percentile(first, .9), "most": max(first, default=None)},
            "words_only": {"runs": len(words), "p50": percentile(words, .5), "p90": percentile(words, .9)},
            "ready_p50": percentile([r["ready"] for r in records if r.get("ready")], .5),
            "asked_for_no_such_tool": sorted({t for r in records for t in r.get("asked_for", [])}),
            "calls_refused": sum(not c["accepted"] for r in records for c in r["calls"]),
            "words_not_copied": sum(quote not in text for quote, text in quotes), "words_given": len(quotes),
            "failed": dict(collections.Counter(r["ended"] for r in records if r["ended"] != "completed")),
            "tokens_in_p50": percentile([r["tokens"][0] for r in records if r.get("tokens")], .5),
            "tokens_out_p50": percentile([r["tokens"][1] for r in records if r.get("tokens")], .5)}


def below(name, cell):
    """Where a cell misses what Moon needs; a question that starts work is never fine."""
    checks = [("intent", min(cell["intent"]) >= 27, "27 of 30 in every run"), ("route", min(cell["route"]) >= 26, "26 of 30 in every run"),
              ("questions taken for work", not cell["questions_taken_for_work"], "none")]
    if name == GATE:
        checks.append(("first call p90", (cell["first_call"]["p90"] or 999) <= SLOW, "%d s" % SLOW))
    return ["%s: %s, needed: %s" % (name, what, needed) for what, fine, needed in checks if not fine]


def main(folder, wanted=CELLS + [IF_SLOW], thresholds=False):
    answers, texts = load("answers.json"), TEXTS
    cells, tables, missing = {}, [], []
    for name, _, _, _, runs in wanted:
        path = os.path.join(folder, name + ".jsonl")
        records = []
        if os.path.exists(path):
            with open(path, encoding="utf-8") as file:
                records = [r for r in map(json.loads, file) if r["final"]]
        # Counted by message and run: a turn that is there twice must not stand in for one that is missing.
        turns = collections.Counter((r["id"], r["run"]) for r in records)
        gone = ["%s run %d" % (i, n) for n in range(1, runs + 1) for i in answers if (i, n) not in turns]
        if gone and (records or name != IF_SLOW[0]):
            missing.append("%s: %d of %d, without %s" % (name, len(gone), runs * len(answers), ", ".join(gone[:5]) + (" and more" if len(gone) > 5 else "")))
        for (ident, number), times in turns.items():
            if times > 1:
                missing.append("%s: %s run %d is there %d times" % (name, ident, number, times))
        records = list({(r["id"], r["run"]): r for r in records}.values())
        if not records:
            continue
        cells[name] = summary(name, records, answers, texts)
        rows = ["## %s (%s)" % (name, ", ".join(cells[name]["model"])), "", "| Message | About | Intent | Route | First call, s | What it did |", "| --- | --- | --- | --- | --- | --- |"]
        for ident in texts:
            mine = sorted((r for r in records if r["id"] == ident), key=lambda r: r["run"])
            if mine:
                marks = [grade(r, answers[ident]) for r in mine]
                rows.append("| %s | %s | %s | %s | %s | %s |" % (
                    ident, answers[ident]["about"], *("%d of %d" % (sum(m[i] for m in marks), len(mine)) for i in (0, 1)),
                    ", ".join(str(r["calls"][0]["at"]) if r["calls"] else "none" for r in mine), " / ".join(dict.fromkeys(map(short, mine)))))
        tables.append("\n".join(rows))
        print("%-22s intent %s of 30, route %s of 30, first call p50 %s s, p90 %s s" % (
            name, cells[name]["intent"], cells[name]["route"], cells[name]["first_call"]["p50"], cells[name]["first_call"]["p90"]))
    with open(os.path.join(folder, "grade.json"), "w", encoding="utf-8") as file:
        json.dump({"gate": GATE, "missing": missing, "cells": cells}, file, indent=1)
    with open(os.path.join(folder, "table.md"), "w", encoding="utf-8") as file:
        file.write("\n\n".join(tables) + "\n")
    for line in missing:
        print("INCOMPLETE " + line)
    short_of = [line for name in cells for line in below(name, cells[name])] if thresholds and not missing else []
    for line in short_of:
        print("BELOW " + line)
    if thresholds and not missing and not short_of:
        print("Every threshold is reached.")
    return 1 if missing or short_of else 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1]))
