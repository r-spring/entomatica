"""Offline protocol sketch. Only the fixed synthetic source enters the projection."""

import json
from pathlib import Path

from jsonschema import Draft202012Validator

HERE = Path(__file__).resolve().parent
DOC = HERE.parents[1] / "docs" / "addons" / "v1"
EXAMPLES = DOC / "examples"
SCHEMA = json.loads((DOC / "counter.schema.json").read_bytes())
LIFE = "task.lifecycle"
STATES = ("queued", "starting", "running", "review", "failed", "done")


def require(condition):
    if not condition:
        raise ValueError("invalid_request")


def unique(pairs):
    require(len(dict(pairs)) == len(pairs))
    return dict(pairs)


def reject_number(_):
    raise ValueError("invalid_request")


def decode(line):
    require(len(line) <= 65536 and line.endswith(b"\n") and b"\n" not in line[:-1])
    value = json.loads(line.decode("utf8"), object_pairs_hook=unique,
                       parse_float=reject_number, parse_constant=reject_number)
    require(isinstance(value, dict))
    pending = [(value, 1)]
    while pending:
        item, depth = pending.pop()
        require(depth <= 16)
        children = item.values() if isinstance(item, dict) else item
        pending.extend((v, depth + 1) for v in children if isinstance(v, (dict, list)))
    return value


def validate(value, kind):
    validator = Draft202012Validator({
        "$defs": SCHEMA["$defs"], "$ref": "#/$defs/" + kind
    })
    require(validator.is_valid(value))


def project():
    # IDs in this frozen source are already synthetic and scoped.
    with (HERE / "events.jsonl").open("rb") as source:
        for index, line in enumerate(source, 1):
            event = decode(line)
            params = event["params"]
            require(event["method"] == "event" and params["stream"] == "s1"
                    and params["seq"] == index)
            if params["topic"] == LIFE:
                record = params["record"]
                yield {k: record[k] for k in
                       ("task_id", "event_id", "revision", "state", "elapsed_ms")}


def simulate():
    manifest = json.loads((EXAMPLES / "manifest.json").read_bytes())
    validate(manifest, "manifest")
    require(manifest == json.loads((DOC.parents[1] / "counter.json").read_bytes()))
    require(manifest["requires"] == [LIFE] and not manifest["optional"])
    transcript = bytearray()

    def wire(frame, kind):
        line = json.dumps(frame, separators=(",", ":")).encode() + b"\n"
        parsed = decode(line)
        validate(parsed, kind)
        transcript.extend(line)
        return parsed

    def exchange(key, method, params, result):
        request = wire(dict(id=key, method=method, params=params), method)
        if method == "subscribe" and request["params"]["topics"] != [LIFE]:
            return wire(dict(id=key, error=dict(code="denied", retryable=False)), "failure")
        return wire(dict(id=key, result=result), method + "Reply")

    hello = exchange("h1", "hello", dict(protocol=1, nonce="demo", grants=[LIFE]),
                     dict(protocol=1, nonce="demo", id=manifest["id"]))
    require(hello["result"] == dict(protocol=1, nonce="demo", id="example.counter"))
    denied = exchange("a1", "subscribe", dict(topics=[LIFE, "turn.usage"]), None)
    require(denied["error"]["code"] == "denied")
    reply = exchange("a2", "subscribe", dict(topics=[LIFE]), dict(topics=[LIFE], stream="counter"))
    stream = reply["result"]["stream"]
    current = {}
    seen = {}
    for seq, record in enumerate(project(), 1):
        params = dict(stream=stream, seq=seq, topic=LIFE, record=record)
        delivered = wire(dict(method="event", params=params), "event")["params"]["record"]
        identity = (delivered["event_id"], delivered["revision"])
        require(delivered["state"] in STATES)
        if identity in seen:
            require(seen[identity] == delivered)
        else:
            seen[identity] = delivered
            current[delivered["task_id"]] = delivered["state"]
        exchange(f"ack{seq}", "ack", dict(stream=stream, seq=seq), dict(cursor=f"c{seq}"))
    counts = {state: sum(value == state for value in current.values()) for state in STATES}
    require(len(seen) == 2 and counts["done"] == 1 and sum(counts.values()) == 1)
    exchange("h2", "health", {}, dict(state="active", accepted=len(seen), dropped=0))
    exchange("h3", "shutdown", dict(reason="stop"), {})
    return transcript, counts


if __name__ == "__main__":
    transcript, counts = simulate()
    require(transcript == (EXAMPLES / "counter.jsonl").read_bytes())
    print("Transcript matched.", counts)
