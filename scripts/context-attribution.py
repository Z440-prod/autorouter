#!/usr/bin/env python3
"""Attribute provider-reported input tokens in Codex session records (~/.codex/sessions/**.jsonl).

Token counts are the provider's. The split is derived from them: `first` is the uncached part of a
session's first request, `new` is uncached input no larger than the growth since the previous
request, and `rebilled` is the rest: context already sent once and not served from cache.
Component sizes are characters actually recorded; tokens for them would only be estimates.
"""
import argparse
import collections
import json
from pathlib import Path

MISS = 1000  # smaller re-billing is block rounding, not a lost cache entry


def split(requests):
    """requests: (input, cached) per provider request, in order."""
    total = collections.Counter()
    previous = None
    for sent, cached in requests:
        uncached = sent - cached
        total.update(requests=1, input=sent, cached=cached, uncached=uncached)
        if previous is None:
            total["first"] += uncached
        else:
            new = min(uncached, max(sent - previous, 0))
            total.update(new=new, rebilled=uncached - new, misses=int(uncached - new > MISS))
        previous = sent
    return total


def read(path):
    requests, chars, model = [], collections.Counter(), None
    for line in Path(path).read_text().splitlines():
        record = json.loads(line)
        payload = record.get("payload", {})
        if record.get("type") == "turn_context":
            model = payload.get("model")
        elif payload.get("type") == "token_count" and payload.get("info"):
            usage = payload["info"]["last_token_usage"]
            requests.append((usage["input_tokens"], usage.get("cached_input_tokens", 0)))
        elif record.get("type") == "response_item":
            kind = payload.get("type", "")
            if kind == "message":
                for part in payload.get("content", []):
                    text = part.get("text", "")
                    tag = text[1:text.find(">")] if text.startswith("<") and ">" in text else "text"
                    chars[f"{payload['role']}:{tag[:40]}"] += len(text)
            else:
                chars["tool results" if kind.endswith("_output") else kind] += len(json.dumps(payload))
    return {"model": model, **split(requests), "recordedChars": dict(chars.most_common())}


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("records", nargs="*", type=Path)
    parser.add_argument("--self-check", action="store_true")
    options = parser.parse_args()
    if options.self_check:
        got = split([(10_000, 6_000), (10_500, 10_000), (11_000, 6_000)])
        assert (got["first"], got["new"], got["rebilled"], got["misses"]) == (4000, 1000, 4500, 1), got
        return print("ok")
    for path in options.records:
        print(json.dumps({"record": path.name, **read(path)}))


if __name__ == "__main__":
    main()
