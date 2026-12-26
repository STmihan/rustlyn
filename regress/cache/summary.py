"""Sums up the output of `cachelab fuzz`: python summary.py <file.jsonl>..."""
import collections
import json
import sys

started, done, died = {}, {}, {}
for name in sys.argv[1:]:
    for line in open(name, encoding="utf-8", errors="replace"):
        try:
            row = json.loads(line)
        except ValueError:
            continue
        key = (name, row["case"])
        if row.get("started"):
            started[key] = row
        elif "died" in row:
            died[key] = row["died"]
        else:
            done[key] = row


def outcome(key):
    if key in died:
        return "died"
    row = done.get(key)
    if row is None:
        return "lost"
    if row.get("same"):
        return "no damage"
    if "panic" in row:
        return "panic"
    if not row["loaded"]:
        return "WRONG answers" if "wrong" in row else "refused"
    if "wrong" not in row:
        return "wrong until compiled" if "before" in row else "taken, answers right"
    return "WRONG table only" if row["wrong"] == "table:1" else "WRONG answers"


for title, field in (("kind", lambda s: s["kind"]), ("where", lambda s: s["what"].split(" ")[0])):
    table = collections.defaultdict(collections.Counter)
    for key, start in started.items():
        table[field(start)][outcome(key)] += 1
        if start["kind"] == "bit" and title == "where":
            table["one bit in " + field(start)][outcome(key)] += 1
    print(f"== by {title}")
    for name, counts in sorted(table.items()):
        print(f"{name:26} {sum(counts.values()):6}  " + ", ".join(f"{k}: {v}" for k, v in counts.most_common()))
total = collections.Counter(outcome(key) for key in started)
print("== all", sum(total.values()), dict(total.most_common()))
rows = [row for row in done.values() if not row.get("same")]
if rows:
    slow = max(rows, key=lambda row: row["ms"])
    fat = max(rows, key=lambda row: row["peak"])
    one = max(rows, key=lambda row: row["largest"])
    print(f"slowest {slow['ms']} ms (case {slow['case']}), most memory {fat['peak'] >> 20} MB (case {fat['case']}), largest piece {one['largest'] >> 20} MB (case {one['case']})")
print("== examples")
seen = collections.Counter()
for key in sorted(started, key=lambda key: key[1]):
    what = outcome(key)
    if what in ("refused", "no damage", "taken, answers right") or seen[what] >= 12:
        continue
    seen[what] += 1
    row = done.get(key, {})
    start = started[key]
    detail = died.get(key) or row.get("panic") or f"{row.get('wrong') or row.get('before')} | {row.get('first') or row.get('beforeFirst')}"
    print(f"[{what}] {key[0]} case {key[1]} {start['kind']} at {start['at']} in {start['what']}: {str(detail)[:420]}")
