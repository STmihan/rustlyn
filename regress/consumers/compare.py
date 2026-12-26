"""Compares the answers of two or more sessions: compare.py REFERENCE OTHER... Exit code 1 if they differ."""

import collections
import json
import sys


def unordered(text):
    def walk(value):
        if isinstance(value, dict):
            return {key: walk(item) for key, item in value.items()}
        if isinstance(value, list) and value and not isinstance(value[0], (int, float)):
            return sorted((walk(item) for item in value), key=lambda item: json.dumps(item, sort_keys=True))
        return value

    try:
        return json.dumps(walk(json.loads(text)), sort_keys=True)
    except ValueError:
        return text


def load(path):
    data = json.load(open(path, encoding="utf-8"))
    data["full"] = {}
    try:
        for line in open(path + ".full", encoding="utf-8"):
            key, text = json.loads(line)
            data["full"][key] = text
    except OSError:
        pass
    return data


def around(one, two):
    at = next((i for i, (a, b) in enumerate(zip(one, two)) if a != b), min(len(one), len(two)))
    return one[max(0, at - 200):at + 200], two[max(0, at - 200):at + 200]


def main():
    first = load(sys.argv[1])
    failed = False
    for path in sys.argv[2:]:
        other = load(path)
        a, b = first["answers"], other["answers"]
        missing = [key for key in a if key not in b]
        extra = [key for key in b if key not in a]
        differ = [key for key in a if key in b and a[key] != b[key]]
        order = [
            key for key in differ
            if unordered(first["full"].get(key, a[key])) == unordered(other["full"].get(key, b[key]))
        ]
        # References are found by several threads and come in the order they were found, in every
        # version: asked twice, one server gives two orders (order.py shows it).
        random_order = {key for key in order if key.split(" | ")[1].startswith("references ")}
        differ = [key for key in differ if key not in random_order]
        order = [key for key in order if key not in random_order]
        kinds = collections.Counter((key.split(" | ")[0], key.split(" | ")[1].split(" ")[0]) for key in differ)
        print(f"\n=== {first['project']} seed {first['seed']}: {first['name']} against {other['name']}: "
              f"{len(a)} answers, {len(differ)} differ ({len(order)} in order only), "
              f"besides {len(random_order)} references in another order, "
              f"{len(missing)} missing, {len(extra)} extra")
        for (stage, method), count in kinds.most_common():
            print(f"  {count:5} {stage} {method}")
        for key in differ[:60]:
            one, two = around(first["full"].get(key, a[key]), other["full"].get(key, b[key]))
            print(f"--- {key}{' (order only)' if key in order else ''}\n  {first['name']}: {one}\n  {other['name']}: {two}")
        for key in (missing + extra)[:20]:
            print(f"--- only in one: {key}")
        failed |= bool(differ or missing or extra)
    for path in sys.argv[1:]:
        data = load(path)
        print(f"\n{data['name']}: {len(data['problems'])} problems, {data['times']}, "
              f"{ {k: v for k, v in data['notes'].items() if k != 'files'} }")
        for text in data["problems"][:15]:
            print("  ", text[:500])
        failed |= bool(data["problems"])
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
