#!/usr/bin/env python3
"""Offline checks for Engram's descriptive BPMN profile, not a BPMN engine."""

import re
import sys
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ARCH = ROOT / "docs/architecture"
B = "{http://www.omg.org/spec/BPMN/20100524/MODEL}"
D = "{http://www.omg.org/spec/BPMN/20100524/DI}"
WAYPOINT = "{http://www.omg.org/spec/DD/20100524/DI}waypoint"
BOUNDS = "{http://www.omg.org/spec/DD/20100524/DC}Bounds"
NODES = {B + kind for kind in ("startEvent", "endEvent", "task", "exclusiveGateway", "boundaryEvent")}
DENIALS = {"P01_auth", "P01_scopeok", "P01_policyok", "P01_allow", "P02_semantic_grant",
           "P02_hash_grant", "P05_gap", "P06_dir", "P08_valid", "P08_match", "P08_stable",
           "M00_pick"}
# A stored duplicate's grant gate must precede every step that exposes its ID
# or content, or merges into it, on both the semantic and the exact path.
GRANT_GATES = {
    "P02_semantic_grant": {"P02_reject_act", "P02_skip_act", "P02_merge_act"},
    "P02_hash_grant": {"P02_conflict_act", "P02_reuse_act", "P02_update_act"},
}
CRITICAL_TRACES = {
    "P01_identity", "P01_policy", "P01_resource", "P01_allow",
    "P02_semantic", "P02_semantic_grant", "P02_reject", "P02_skip", "P02_merge", "P02_hash",
    "P02_hash_grant",
    "P02_conflict", "P02_reuse", "P02_update", "P02_commit", "P02_post", "P02_recover",
    "P03_scope", "P04_expire", "P04_simulate", "P05_gap", "P05_cursor", "P06_dir",
    "P06_transfer", "P07_baseline", "P08_match",
}
LINK = re.compile(r"\[`(\w+)`\]\(\.\./\.\./([\w./-]+)#L(\d+)\)")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def reachable(seeds, edges):
    seen = set(seeds)
    while True:
        extra = {b for a, b in edges if a in seen} - seen
        if not extra:
            return seen
        seen.update(extra)


def check_process(process):
    key = process.attrib["id"]
    require(process.get("isExecutable") == "false", f"{key}: expected descriptive model")
    nodes = {n.attrib["id"]: n for n in process if n.tag in NODES}
    flows = {f.attrib["id"]: f for f in process.findall(B + "sequenceFlow")}
    edges = []
    for f in flows.values():
        a, b = f.attrib["sourceRef"], f.attrib["targetRef"]
        require(a in nodes and b in nodes, f"{key}: dangling or cross-process flow {a} -> {b}")
        edges.append((a, b))
    starts, ends = set(), set()
    for name, node in nodes.items():
        for side, attr in (("incoming", "targetRef"), ("outgoing", "sourceRef")):
            refs = [x.text for x in node.findall(B + side)]
            expected = [i for i, f in flows.items() if f.get(attr) == name]
            require(Counter(refs) == Counter(expected), f"{name}: inconsistent {side}")
        incoming = node.findall(B + "incoming")
        outgoing = node.findall(B + "outgoing")
        if node.tag == B + "startEvent":
            require(not incoming, f"{name}: incoming start")
            starts.add(name)
        elif node.tag == B + "endEvent":
            require(not outgoing, f"{name}: outgoing end")
            require(node.get("name", "").strip() not in {"", "Sim", "Não"}, f"{name}: missing outcome")
            ends.add(name)
        elif node.tag == B + "boundaryEvent":
            parent = node.get("attachedToRef")
            require(not incoming and parent in nodes and nodes[parent].tag == B + "task"
                    and node.get("cancelActivity") == "true"
                    and node.find(B + "errorEventDefinition") is not None,
                    f"{name}: invalid interrupting error boundary")
            edges.append((parent, name))
        elif node.tag == B + "exclusiveGateway":
            if node.get("gatewayDirection") == "Diverging":
                labels = [flows[x.text].get("name") for x in outgoing]
                require(len(labels) >= 2 and all(labels) and len(set(labels)) == len(labels),
                        f"{name}: ambiguous alternatives")
            else:
                require(len(incoming) > 1 and len(outgoing) == 1, f"{name}: invalid merge")
        default = node.get("default")
        if default or name in DENIALS:
            require(default in [x.text for x in outgoing], f"{name}: missing or invalid default")
            if name in DENIALS:
                negative = "M00_reject" if name == "M00_pick" else (
                    name + "_act" if name + "_act" in nodes else name + "_stop"
                )
                require(flows[default].get("name") == "Não"
                        and flows[default].get("targetRef") == negative,
                        f"{name}: unsafe default")
    require(starts and ends and reachable(starts, edges) == nodes.keys()
            and reachable(ends, [(b, a) for a, b in edges]) == nodes.keys(),
            f"{key}: disconnected node or unreachable end")
    for gate, exposed in GRANT_GATES.items():
        if gate.startswith(key + "_"):
            require(gate in nodes and exposed <= set(nodes), f"{gate}: guard missing")
            bypass = reachable(starts, [(a, b) for a, b in edges if gate not in (a, b)])
            denied = reachable({gate + "_act"}, edges)
            require(not exposed & (bypass | denied), f"{gate}: target exposed without a grant")
    return set(nodes), set(flows)


def check_xml(root, key):
    require(root.tag == B + "definitions", f"{key}: not BPMN")
    ids = [el.get("id") for el in root.iter() if "id" in el.attrib]
    require(all(ids) and len(ids) == len(set(ids)), f"{key}: duplicate or empty ID")
    processes = root.findall(B + "process")
    require([p.get("id") for p in processes] == [key], f"{key}: unexpected process")
    process = processes[0]
    nodes, flows = check_process(process)
    require({n for n in DENIALS if n.startswith(key + "_")} <= nodes, f"{key}: guard missing")
    shapes = nodes.copy()
    plane = root.find(D + "BPMNDiagram/" + D + "BPMNPlane")
    require(plane is not None, f"{key}: missing DI")
    plane_id = key
    if key == "M00":
        co = root.find(B + "collaboration")
        require(co is not None, "missing collaboration")
        plane_id = co.attrib["id"]
        participants = {n.get("id"): n.get("processRef") for n in co.findall(B + "participant")}
        require(participants == {"Client": None, "Server": key}, "incorrect participants")
        lanes = process.findall(".//" + B + "lane")
        require(Counter(x.text for lane in lanes for x in lane.findall(B + "flowNodeRef"))
                == Counter(nodes), "lane coverage")
        messages = co.findall(B + "messageFlow")
        require(Counter((m.get("sourceRef"), m.get("targetRef")) for m in messages)
                == Counter([("Client", "M00_receive"), ("M00_respond", "Client")]),
                "incorrect request/reply")
        shapes.update(participants)
        shapes.update(l.attrib["id"] for l in lanes)
        flows.update(m.attrib["id"] for m in messages)
        stores = {s.get("id") for s in root.findall(B + "dataStore")}
        refs = process.findall(B + "dataStoreReference")
        require(refs and all(s.get("dataStoreRef") in stores for s in refs), "missing store")
        shapes.update(s.attrib["id"] for s in refs)
        associations = process.findall(B + "association")
        require(len(associations) == 1 and associations[0].get("sourceRef") == "M00_handler"
                and associations[0].get("targetRef") in {s.get("id") for s in refs},
                "missing or broken SQLite association")
        flows.add(associations[0].attrib["id"])
    require(plane.get("bpmnElement") == plane_id, f"{key}: wrong DI plane")
    for tag, expected in (("BPMNShape", shapes), ("BPMNEdge", flows)):
        drawn = plane.findall(D + tag)
        require(Counter(s.get("bpmnElement") for s in drawn) == Counter(expected),
                f"{key}: incomplete {tag} coverage")
        for s in drawn:
            require(s.find(BOUNDS) is not None if tag == "BPMNShape" else len(s.findall(WAYPOINT)) >= 2,
                    f"{key}: missing geometry for {s.get('bpmnElement')}")
    return nodes


def check_matrix(text, nodes):
    covered = set()
    rows = 0
    for line in text.splitlines():
        if not line.startswith("| ["):
            continue
        match = re.match(r"\| \[`(P\d\d_\w+)`\]\(as-is/(P\d\d)\.bpmn\)", line)
        require(match and match[1] in nodes.get(match[2], set()), f"invalid trace: {line[:65]}")
        links = LINK.findall(line)
        require(len(links) == 2, f"{match[1]}: expected source and test")
        for symbol, rel, number in links:
            path = (ROOT / rel).resolve()
            require(ROOT in path.parents and path.suffix in {".rs", ".py", ".sh"}, "invalid path")
            lines = path.read_text(encoding="utf-8").splitlines()
            n = int(number)
            require(1 <= n <= len(lines) and re.search(
                r"(?:\b(?:fn|def)\s+|^)" + re.escape(symbol) + r"\s*\(", lines[n-1]),
                f"{match[1]}: stale link {rel}:{n} ({symbol})")
        covered.add(match[1])
        rows += 1
    missing = CRITICAL_TRACES - covered
    require(not missing, f"missing AS-IS traces: {sorted(missing)}")
    return rows


def main():
    nodes = {}
    for folder, prefix in (("as-is", "P"), ("to-be", "T")):
        required = {f"{prefix}{i:02}" for i in range(1, 9)}
        if prefix == "P":
            required.add("M00")
        require({p.stem for p in (ARCH / folder).glob("*.bpmn")} == required, folder + ": inventory")
        for key in sorted(required):
            path = ARCH / folder / (key + ".bpmn")
            nodes[key] = check_xml(ET.parse(path).getroot(), key)
    rows = check_matrix((ARCH / "rastreabilidade.md").read_text(encoding="utf-8"), nodes)
    print(f"BPMN: {len(nodes)} models; {sum(map(len, nodes.values()))} nodes; {rows} trace links OK")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, ET.ParseError, OSError) as error:
        sys.exit(f"BPMN: {error}")
