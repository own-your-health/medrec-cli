"""Writes wearables.ndjson: googlehealth's invented dogfood stream (v0.1.0's
shape), with repeats added where the real export repeats: two weights and two
body-fat readings on one day, a nap beside a night's sleep, and two exercise
sessions on one date, and one heart-rate sample within a day (refused). Run: python3 -I make.py SOURCE > wearables.ndjson"""
import copy, json, sys

lines = [json.loads(l) for l in open(sys.argv[1])]
head, body, tail = lines[0], lines[1:-1], lines[-1]
head["patient"]["label"] = "Wearable test"
by_id = {r["id"]: r for r in body}

def again(rid, new_id, change):
    r = copy.deepcopy(by_id[rid])
    r["id"] = new_id
    change(r)
    body.append(r)

def at(r, when):
    r["effectiveDateTime"] = when

again("gh-weight-weight0001", "gh-weight-weight0002",
      lambda r: (at(r, r["effectiveDateTime"][:10] + "T19:30:00-05:00"),
                 r["valueQuantity"].update(value=r["valueQuantity"]["value"] + 0.4)))
again("gh-body-fat-bodyfat0001", "gh-body-fat-bodyfat0002",
      lambda r: (at(r, r["effectiveDateTime"][:10] + "T19:30:00-05:00"),
                 r["valueQuantity"].update(value=r["valueQuantity"]["value"] + 0.2)))

def nap(r):
    day = next(e["valueDate"] for e in r["extension"] if e["url"].endswith("civil-date"))
    r["effectivePeriod"] = {"start": day + "T13:10:00-05:00", "end": day + "T13:40:00-05:00"}
    r["valueQuantity"]["value"] = 30
    r["note"] = [{"text": "Nap"}]
    r.pop("component", None)
again("gh-sleep-sleep0002", "gh-sleep-sleep0003", nap)

def second_walk(r):
    s = r["effectivePeriod"]["start"][:10]
    r["effectivePeriod"] = {"start": s + "T17:00:00-05:00", "end": s + "T17:25:00-05:00"}
    r["valueQuantity"]["value"] = 25
again("gh-exercise-exercise0001", "gh-exercise-exercise0002", second_walk)

def intraday(r):
    r["meta"]["tag"][0]["code"] = "wearable-intraday"
    r["effectiveDateTime"] = r["effectiveDateTime"][:10] + "T08:15:00-05:00"
    r["valueQuantity"]["value"] = 88
again("gh-hr-2026-03-02", "gh-hr-sample0001", intraday)

counts = {}
for r in body:
    counts[r["resourceType"]] = counts.get(r["resourceType"], 0) + 1
tail["counts"] = counts
for l in [head, *body, tail]:
    print(json.dumps(l, separators=(",", ":")))
