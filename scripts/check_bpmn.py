#!/usr/bin/env python3
"""Offline checks for Engram's descriptive BPMN profile, not a BPMN engine."""

import ast
import functools
import math
import re
import sys
import xml.etree.ElementTree as ET
from collections import Counter, deque
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ARCH = ROOT / "docs/architecture"
B = "{http://www.omg.org/spec/BPMN/20100524/MODEL}"
D = "{http://www.omg.org/spec/BPMN/20100524/DI}"
WAYPOINT = "{http://www.omg.org/spec/DD/20100524/DI}waypoint"
BOUNDS = "{http://www.omg.org/spec/DD/20100524/DC}Bounds"
NODES = {B + kind for kind in ("startEvent", "endEvent", "task", "exclusiveGateway", "boundaryEvent")}
ALLOWED_DEFINITIONS_CHILDREN = {B + "process", B + "collaboration", B + "dataStore", D + "BPMNDiagram"}
ALLOWED_COLLABORATION_CHILDREN = {B + "documentation", B + "participant", B + "messageFlow"}
ALLOWED_PROCESS_CHILDREN = NODES | {
    B + "documentation", B + "laneSet", B + "sequenceFlow", B + "dataStoreReference", B + "association",
}
# Per OMG BPMN 2.0.2 Section 7.6 (Table 7.1 / 9.1), message flows cannot connect
# to/from gateways or boundary events, cannot start at a startEvent, and cannot target an endEvent.
MESSAGE_FLOW_SOURCE_TAGS = {B + "task", B + "endEvent"}
MESSAGE_FLOW_TARGET_TAGS = {B + "task", B + "startEvent"}
DENIALS = {
    "P01_auth", "P01_scopeok", "P01_policyok", "P01_allow",
    "P02_semantic_grant", "P02_hash_grant",
    "P05_gap", "P06_dir", "P08_valid", "P08_match", "P08_stable",
    "M00_pick", "ME_allow",
    "P09_lock", "P09_cli_lock", "P09_bind", "P09_quiescent",
    "P10_auth", "P10_grant", "P10_idor", "P10_conflict",
    "P11_idor", "P11_raw_gate",
    "P12_batch_ok", "P12_neural_gate",
    "P13_access", "P13_palace_gate",
    "P14_doc_guard", "P14_rlimit", "P14_media_guard", "P14_av_guard",
    "P15_hook_gate", "P15_post_gate", "P15_scope",
    "P16_lock", "P16_garden_snap", "P16_confirm_gate", "P16_apply_gate",
    "P17_id_scope", "P17_decay_limit", "P17_route_ok", "P17_digest_scope",
    "P18_lock_guard", "P18_preflight", "P18_md_fs", "P18_md_ws", "P18_snap_guard",
    "P19_queue", "P19_origin", "P19_ws_scope", "P19_grpc_auth", "P19_ssrf",
    "P20_open", "P20_align", "P20_advertised", "P20_claims",
    "P21_scope_ok", "P21_review_ok", "P21_eligible", "P21_ret_ok",
    "P22_supply_ok", "P22_gate_ok", "P22_pre_ok", "P22_dryrun",
}
# Each gate must be a diverging exclusiveGateway that dominates its guarded targets
# (no bypass around the gate), its denial default branch must never reach the guarded
# targets, and its allow branch must reach them.
GRANT_GATES = {
    "P01_auth": {"P01_dispatch"},
    "P01_scopeok": {"P01_dispatch"},
    "P01_policyok": {"P01_dispatch"},
    "P01_allow": {"P01_dispatch"},
    "P02_semantic_grant": {"P02_reject_act", "P02_skip_act", "P02_merge_act"},
    "P02_hash_grant": {"P02_conflict_act", "P02_reuse_act", "P02_update_act"},
    "M00_pick": {"M00_handler"},
    "ME_allow": {"ME_dispatch"},
    "P09_lock": {"P09_open"},
    "P09_cli_lock": {"P09_cli_run"},
    "P09_bind": {"P09_serve"},
    "P10_auth": {"P10_exec"},
    "P10_grant": {"P10_exec"},
    "P10_idor": {"P10_exec"},
    "P10_conflict": {"P10_link"},
    "P11_idor": {"P11_update", "P11_delete"},
    "P11_raw_gate": {"P11_record"},
    "P12_batch_ok": {"P12_hnsw_sync"},
    "P13_access": {"P13_links"},
    "P13_palace_gate": {"P13_palace_render"},
    "P14_doc_guard": {"P14_chunk"},
    "P14_rlimit": {"P14_pdf_parse"},
    "P14_media_guard": {"P14_media_proc"},
    "P14_av_guard": {"P14_av_proc"},
    "P15_hook_gate": {"P15_drain"},
    "P15_post_gate": {"P15_post_tool"},
    "P15_scope": {"P15_assemble"},
    "P16_lock": {"P16_offline"},
    "P16_garden_snap": {"P16_garden"},
    "P16_confirm_gate": {"P16_idem", "P16_apply_gate", "P16_apply"},
    "P16_apply_gate": {"P16_apply"},
    "P17_id_scope": {"P17_apply_update"},
    "P17_decay_limit": {"P17_apply_update"},
    "P18_lock_guard": {"P18_stage_replay"},
    "P18_preflight": {"P18_stage_replay"},
    "P18_md_fs": {"P18_md_apply"},
    "P18_md_ws": {"P18_md_apply"},
    "P18_snap_guard": {"P18_snap_load"},
    "P19_queue": {"P19_dispatch"},
    "P19_origin": {"P19_stream"},
    "P19_ws_scope": {"P19_stream"},
    "P19_grpc_auth": {"P19_grpc_stream"},
    "P19_ssrf": {"P19_langfuse"},
    "P20_open": {"P20_decode"},
    "P21_scope_ok": {"P21_gate"},
    "P21_review_ok": {"P21_merge"},
    "P21_eligible": {"P21_end"},
    "P22_supply_ok": {"P22_gate"},
    "P22_gate_ok": {"P22_required"},
    "P22_pre_ok": {"P22_build"},
    "P22_dryrun": {"P22_publish"},
}
CRITICAL_TRACES = {
    "P01_identity", "P01_policy", "P01_resource", "P01_allow",
    "P02_semantic", "P02_semantic_grant", "P02_reject", "P02_skip", "P02_merge", "P02_hash",
    "P02_hash_grant",
    "P02_conflict", "P02_reuse", "P02_update", "P02_commit", "P02_post", "P02_recover",
    "P03_scope", "P04_expire", "P04_simulate", "P05_gap", "P05_cursor", "P06_dir",
    "P06_transfer", "P07_baseline", "P08_match",
    "P09_lock", "P09_cli_lock", "P09_open", "P09_migrate", "P09_bind", "P09_serve", "P09_drain",
    "P10_token", "P10_auth", "P10_grant", "P10_idor", "P10_exec", "P10_conflict", "P10_link",
    "P11_idor", "P11_update", "P11_delete", "P11_lifecycle", "P11_blocks", "P11_redact",
    "P11_raw_gate", "P11_bundle",
    "P12_provider", "P12_batch_ok", "P12_hnsw_sync", "P12_meili", "P12_warmup",
    "P12_candidates", "P12_neural_gate", "P12_wasm",
    "P13_access", "P13_links", "P13_temporal", "P13_duckdb", "P13_palace_gate", "P13_palace_render",
    "P14_doc_guard", "P14_chunk", "P14_rlimit", "P14_pdf_parse", "P14_media_guard",
    "P14_media_proc", "P14_av_guard", "P14_av_proc", "P14_media_store",
    "P15_hook_gate", "P15_drain", "P15_post_tool", "P15_stop_hook", "P15_pol_summary",
    "P15_enqueue", "P15_scope", "P15_project", "P15_assemble", "P15_handoff",
    "P16_lock", "P16_pipe", "P16_offline", "P16_batch", "P16_quality", "P16_garden_snap",
    "P16_candidates", "P16_writeback", "P16_review", "P16_apply_gate",
    "P17_agent_tick", "P17_extract", "P17_id_scope", "P17_policy_score", "P17_decay_limit",
    "P17_compress", "P17_route_ok", "P17_digest_scope",
    "P18_wal_extract", "P18_lock_guard", "P18_preflight", "P18_stage_replay", "P18_active_vac",
    "P18_md_fs", "P18_md_ws", "P18_snap_inspect", "P18_snap_guard", "P18_attest",
    "P19_queue", "P19_dispatch", "P19_drain", "P19_origin", "P19_ws_scope", "P19_grpc_auth",
    "P19_stream", "P19_ssrf", "P19_langfuse", "P19_lf_status",
    "P20_serialize", "P20_open", "P20_decode", "P20_reference", "P20_sweep",
    "P20_align", "P20_advertised", "P20_claims",
    "P21_context", "P21_sandbox", "P21_scope", "P21_gate", "P21_review",
    "P21_merge", "P21_standing", "P21_retention",
    "P22_scanners", "P22_supply", "P22_gate", "P22_required", "P22_nightly",
    "P22_preflight", "P22_sdk_pre", "P22_build",
}
REQUIRED_GATE_DOMINANCE = {
    "P16_idem": {"P16_apply_gate", "P16_apply"},
    "P16_dryrun_gate": {"P16_apply"},
}
REQUIRED_GATE_BRANCHES = {
    "P16_idem": {"Sim": "P16_idem_stop", "Não": "P16_apply_gate"},
    "P16_dryrun_gate": {"Sim": "P16_dryrun_stop", "Não": "P16_apply"},
}
AS_IS_PROCESS_COUNT = 22
TO_BE_PROCESS_COUNT = 8
MASTER_FILE = "engram-repo-completo.bpmn"
MASTER_PARTICIPANT_COUNT = 5
MASTER_LANE_COUNT = 17
MASTER_DATA_STORE_COUNT = 6
MASTER_PARTICIPANTS = {
    "Part_Clients": "Proc_Clients",
    "Part_Edge": "Proc_Edge",
    "Part_Core": "Proc_Core",
    "Part_Sync": "Proc_Sync",
    "Part_Eng": "Proc_Eng",
}
MASTER_GATEWAYS = {
    "Proc_Clients": {
        "MC_sdk_mode": "Diverging",
        "MC_sdk_join": "Converging",
        "MC_host_mode": "Diverging",
        "MC_host_join": "Converging",
    },
    "Proc_Edge": {
        "ME_rt_mode": "Diverging",
        "ME_boot_join": "Converging",
        "ME_allow": "Diverging",
        "ME_join": "Converging",
    },
    "Proc_Core": {
        "MK_domain_pick": "Diverging",
        "MK_domain_join": "Converging",
    },
    "Proc_Sync": {},
    "Proc_Eng": {},
}
MASTER_PROCESS_FLOWS = {
    "Proc_Clients": Counter([
        ("MC_sdk_start", "MC_sdk_mode"), ("MC_sdk_mode", "MC_sdk_call"),
        ("MC_sdk_call", "MC_sdk_recv"), ("MC_sdk_recv", "MC_sdk_join"),
        ("MC_sdk_mode", "MC_wasm_eval"), ("MC_wasm_eval", "MC_sdk_join"),
        ("MC_sdk_join", "MC_sdk_end"), ("MC_host_start", "MC_host_mode"),
        ("MC_host_mode", "MC_mcp_host"), ("MC_host_mode", "MC_stream_sub"),
        ("MC_mcp_host", "MC_host_join"), ("MC_stream_sub", "MC_host_join"),
        ("MC_host_join", "MC_host_end"), ("MC_watch_start", "MC_watch_buf"),
        ("MC_watch_buf", "MC_watch_end"),
    ]),
    "Proc_Edge": Counter([
        ("ME_boot_start", "ME_lock_open"), ("ME_lock_open", "ME_rt_mode"),
        ("ME_rt_mode", "ME_serve_rt"), ("ME_serve_rt", "ME_shutdown"),
        ("ME_shutdown", "ME_boot_join"), ("ME_rt_mode", "ME_cli_bench"),
        ("ME_cli_bench", "ME_boot_join"), ("ME_boot_join", "ME_boot_end"),
        ("ME_req_start", "ME_ingress"), ("ME_ingress", "ME_authz"),
        ("ME_respond", "ME_req_end"), ("ME_sub_start", "ME_sub_serve"),
        ("ME_sub_serve", "ME_sub_end"), ("ME_authz", "ME_allow"),
        ("ME_allow", "ME_dispatch"), ("ME_allow", "ME_deny"),
        ("ME_dispatch", "ME_join"), ("ME_deny", "ME_join"),
        ("ME_join", "ME_respond"),
    ]),
    "Proc_Core": Counter([
        ("MK_call_start", "MK_route"), ("MK_route", "MK_domain_pick"),
        ("MK_domain_pick", "MK_mem_ops"), ("MK_mem_ops", "MK_domain_join"),
        ("MK_domain_join", "MK_result"), ("MK_result", "MK_call_end"),
        ("MK_domain_pick", "MK_search_ops"), ("MK_search_ops", "MK_domain_join"),
        ("MK_bg_start", "MK_embed_bg"), ("MK_embed_bg", "MK_bg_end"),
        ("MK_domain_pick", "MK_graph_ops"), ("MK_graph_ops", "MK_domain_join"),
        ("MK_domain_pick", "MK_ingest_ops"), ("MK_ingest_ops", "MK_domain_join"),
        ("MK_domain_pick", "MK_intel_ops"), ("MK_intel_ops", "MK_domain_join"),
    ]),
    "Proc_Sync": Counter([
        ("MS_delta_start", "MS_delta"), ("MS_delta", "MS_delta_end"),
        ("MS_cloud_start", "MS_cloud"), ("MS_cloud", "MS_cloud_end"),
        ("MS_lf_start", "MS_langfuse"), ("MS_langfuse", "MS_lf_end"),
        ("MS_wal_start", "MS_wal"), ("MS_wal", "MS_wal_end"),
        ("MS_port_start", "MS_md_snap"), ("MS_md_snap", "MS_port_end"),
    ]),
    "Proc_Eng": Counter([
        ("MG_loc_start", "MG_ci_local"), ("MG_ci_local", "MG_loc_end"),
        ("MG_prov_start", "MG_prov"), ("MG_prov", "MG_prov_end"),
        ("MG_har_start", "MG_h_run"), ("MG_h_run", "MG_h_gate"),
        ("MG_h_gate", "MG_har_end"), ("MG_ops_start", "MG_h_ops"),
        ("MG_h_ops", "MG_ops_end"), ("MG_rem_start", "MG_sec_gate"),
        ("MG_sec_gate", "MG_rem_end"), ("MG_rel_start", "MG_release"),
        ("MG_release", "MG_rel_end"),
    ]),
}
MASTER_MESSAGE_FLOWS = Counter([
    ("MC_sdk_call", "ME_ingress"),
    ("ME_respond", "MC_sdk_recv"),
    ("MC_mcp_host", "ME_ingress"),
    ("MC_stream_sub", "ME_sub_serve"),
    ("ME_sub_serve", "MC_stream_sub"),
    ("MC_watch_buf", "ME_ingress"),
    ("ME_dispatch", "MK_route"),
    ("MK_result", "ME_respond"),
])
MASTER_ASSOCIATIONS = {
    "Proc_Clients": Counter(),
    "Proc_Edge": Counter([("ME_lock_open", "ME_DS_SQLite")]),
    "Proc_Core": Counter([
        ("MK_mem_ops", "MK_DS_SQLite"),
        ("MK_embed_bg", "MK_DS_HNSW"),
        ("MK_graph_ops", "MK_DS_DuckDB"),
    ]),
    "Proc_Sync": Counter([
        ("MS_cloud", "MS_DS_Cloud"),
        ("MS_md_snap", "MS_DS_Port"),
    ]),
    "Proc_Eng": Counter([("MG_h_gate", "MG_DS_Harness")]),
}
MASTER_DATA_STORE_REFS = {
    "Proc_Clients": {},
    "Proc_Edge": {"ME_DS_SQLite": "DS_SQLite"},
    "Proc_Core": {
        "MK_DS_SQLite": "DS_SQLite",
        "MK_DS_HNSW": "DS_HNSW",
        "MK_DS_DuckDB": "DS_DuckDB",
    },
    "Proc_Sync": {
        "MS_DS_Cloud": "DS_Cloud",
        "MS_DS_Port": "DS_Port",
    },
    "Proc_Eng": {"MG_DS_Harness": "DS_Harness"},
}
MASTER_CORE_DOMAIN_TASKS = {
    "MK_mem_ops", "MK_search_ops", "MK_graph_ops", "MK_ingest_ops", "MK_intel_ops",
}
MASTER_CORE_BG_NODES = {"MK_bg_start", "MK_embed_bg", "MK_bg_end"}
MASTER_EDGE_BOOT_NODES = {
    "ME_boot_start", "ME_lock_open", "ME_rt_mode", "ME_serve_rt",
    "ME_shutdown", "ME_cli_bench", "ME_boot_join", "ME_boot_end",
}
MASTER_EDGE_MCP_NODES = {
    "ME_req_start", "ME_ingress", "ME_authz", "ME_allow",
    "ME_dispatch", "ME_deny", "ME_join", "ME_respond", "ME_req_end",
}
MASTER_EDGE_REALTIME_NODES = {"ME_sub_start", "ME_sub_serve", "ME_sub_end"}
TS_NON_DECL_KEYWORDS = {
    "if", "for", "while", "switch", "catch", "return", "throw", "typeof",
    "new", "delete", "void", "await", "else", "with", "super", "constructor",
    "yield", "case", "default", "try", "finally", "do", "class", "function",
    "var", "let", "const", "import", "export", "break", "continue", "debugger",
    "in", "instanceof",
}
LINK = re.compile(r"\[`([^`]+)`\]\(\.\./\.\./([\w./-]+)#L(\d+)\)")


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


def _parse_float(value, label):
    require(value is not None, f"{label}: missing numeric coordinate")
    try:
        parsed = float(value)
    except ValueError as err:
        raise ValueError(f"{label}: non-numeric coordinate {value!r}") from err
    require(math.isfinite(parsed), f"{label}: non-finite coordinate {value!r}")
    return parsed


def _check_bounds(bounds, label):
    require(bounds is not None, f"{label}: missing Bounds")
    x = _parse_float(bounds.get("x"), label)
    y = _parse_float(bounds.get("y"), label)
    w = _parse_float(bounds.get("width"), label)
    h = _parse_float(bounds.get("height"), label)
    require(x >= 0 and y >= 0, f"{label}: negative Bounds origin ({x}, {y})")
    require(w > 0 and h > 0, f"{label}: non-positive Bounds dimensions ({w}x{h})")
    return (x, y, w, h)


def _dist_to_rect(px, py, rect):
    rx, ry, rw, rh = rect
    dx = max(rx - px, 0.0, px - (rx + rw))
    dy = max(ry - py, 0.0, py - (ry + rh))
    return math.hypot(dx, dy)


def check_di_geometry(plane, shapes, flows, key, by_id, lanes=None, require_lane_header=False):
    shape_rects = {}
    drawn_shapes = plane.findall(D + "BPMNShape")
    require(Counter(s.get("bpmnElement") for s in drawn_shapes) == Counter(shapes),
            f"{key}: incomplete BPMNShape coverage")
    for s in drawn_shapes:
        elem = s.get("bpmnElement")
        label = f"{key}:{elem}"
        shape_rects[elem] = _check_bounds(s.find(BOUNDS), label)
        lbl = s.find(D + "BPMNLabel")
        if lbl is not None:
            _check_bounds(lbl.find(BOUNDS), f"{label}:label")

    drawn_edges = plane.findall(D + "BPMNEdge")
    require(Counter(s.get("bpmnElement") for s in drawn_edges) == Counter(flows),
            f"{key}: incomplete BPMNEdge coverage")
    for s in drawn_edges:
        elem = s.get("bpmnElement")
        label = f"{key}:{elem}"
        wps = s.findall(WAYPOINT)
        require(len(wps) >= 2, f"{label}: missing waypoints")
        pts = [(_parse_float(w.get("x"), label), _parse_float(w.get("y"), label)) for w in wps]
        require(all(x >= 0 and y >= 0 for x, y in pts), f"{label}: negative waypoint")
        require(any(p != pts[0] for p in pts[1:]), f"{label}: zero-length edge")
        el = by_id.get(elem)
        if el is not None:
            src, tgt = el.get("sourceRef"), el.get("targetRef")
            if src in shape_rects:
                require(_dist_to_rect(pts[0][0], pts[0][1], shape_rects[src]) <= 2.0,
                        f"{label}: start waypoint detached from source {src}")
            if tgt in shape_rects:
                require(_dist_to_rect(pts[-1][0], pts[-1][1], shape_rects[tgt]) <= 2.0,
                        f"{label}: end waypoint detached from target {tgt}")
        lbl = s.find(D + "BPMNLabel")
        if lbl is not None:
            _check_bounds(lbl.find(BOUNDS), f"{label}:label")

    if lanes:
        header = 30.0 if require_lane_header else 0.0
        for lane in lanes:
            lid = lane.attrib["id"]
            lx, ly, lw, lh = shape_rects[lid]
            for ref in lane.findall(B + "flowNodeRef"):
                nid = ref.text
                nx, ny, nw, nh = shape_rects[nid]
                require(
                    lx + header <= nx and nx + nw <= lx + lw
                    and ly <= ny and ny + nh <= ly + lh,
                    f"{key}: node {nid} outside lane {lid} bounds",
                )


def _denial_target_for(name, nodes):
    if name == "M00_pick":
        return "M00_reject"
    if name == "ME_allow":
        return "ME_deny"
    return name + "_act" if name + "_act" in nodes else name + "_stop"


def check_process(process):
    key = process.attrib["id"]
    require(process.get("isExecutable") == "false", f"{key}: expected descriptive model")
    for child in process:
        require(child.tag in ALLOWED_PROCESS_CHILDREN,
                f"{key}: unsupported BPMN process element {child.tag}")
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
            if name in DENIALS:
                require(node.tag == B + "exclusiveGateway"
                        and node.get("gatewayDirection") == "Diverging",
                        f"{name}: denial guard must be a diverging exclusiveGateway")
            require(default in [x.text for x in outgoing], f"{name}: missing or invalid default")
            if name in DENIALS:
                require(len(outgoing) == 2,
                        f"{name}: denial guard must be binary (exactly 2 outgoing flows)")
                negative = _denial_target_for(name, nodes)
                require(flows[default].get("name") == "Não"
                        and flows[default].get("targetRef") == negative,
                        f"{name}: unsafe default")
                other = [x.text for x in outgoing if x.text != default][0]
                require(flows[other].get("name") == "Sim"
                        and flows[other].get("targetRef") != negative,
                        f"{name}: binary denial guard positive branch must be labeled 'Sim'")
    require(starts and ends and reachable(starts, edges) == nodes.keys()
            and reachable(ends, [(b, a) for a, b in edges]) == nodes.keys(),
            f"{key}: disconnected node or unreachable end")

    # Enforce guard type, dominance, denial isolation, and allow-branch reachability
    for gate, exposed in GRANT_GATES.items():
        belongs = gate.startswith(key + "_") or gate in nodes
        if not belongs:
            continue
        require(gate in nodes and exposed <= set(nodes), f"{gate}: guard or target missing")
        require(nodes[gate].tag == B + "exclusiveGateway"
                and nodes[gate].get("gatewayDirection") == "Diverging",
                f"{gate}: grant guard must be a diverging exclusiveGateway")
        default_fid = nodes[gate].get("default")
        require(default_fid in flows, f"{gate}: missing default denial flow")
        denial_target = flows[default_fid].get("targetRef")
        allow_targets = {
            flows[x.text].get("targetRef")
            for x in nodes[gate].findall(B + "outgoing")
            if x.text != default_fid
        }
        bypass = reachable(starts, [(a, b) for a, b in edges if gate not in (a, b)])
        denied = reachable({denial_target}, edges)
        allowed = reachable(allow_targets, edges)
        require(not exposed & (bypass | denied), f"{gate}: target exposed without a grant")
        require(exposed <= allowed, f"{gate}: allow branch does not reach guarded target")
    for gate, dominated in REQUIRED_GATE_DOMINANCE.items():
        belongs = gate.startswith(key + "_") or gate in nodes
        if not belongs:
            continue
        require(gate in nodes and dominated <= set(nodes), f"{gate}: required gate or target missing")
        require(nodes[gate].tag == B + "exclusiveGateway"
                and nodes[gate].get("gatewayDirection") == "Diverging",
                f"{gate}: required gate must be a diverging exclusiveGateway")
        bypass = reachable(starts, [(a, b) for a, b in edges if gate not in (a, b)])
        require(not dominated & bypass, f"{gate}: downstream target bypasses required gate")
        if gate in REQUIRED_GATE_BRANCHES:
            actual_branches = {
                flows[x.text].get("name"): flows[x.text].get("targetRef")
                for x in nodes[gate].findall(B + "outgoing")
            }
            require(actual_branches == REQUIRED_GATE_BRANCHES[gate],
                    f"{gate}: unexpected gateway branch mapping {actual_branches}")
    return set(nodes), set(flows), starts, edges


def check_xml(root, key):
    require(root.tag == B + "definitions", f"{key}: not BPMN")
    for child in root:
        require(child.tag in ALLOWED_DEFINITIONS_CHILDREN,
                f"{key}: unsupported BPMN definitions element {child.tag}")
    ids = [el.get("id") for el in root.iter() if "id" in el.attrib]
    require(all(ids) and len(ids) == len(set(ids)), f"{key}: duplicate or empty ID")
    by_id = {el.get("id"): el for el in root.iter() if "id" in el.attrib}
    processes = root.findall(B + "process")
    require([p.get("id") for p in processes] == [key], f"{key}: unexpected process")
    process = processes[0]
    nodes, flows, _, _ = check_process(process)
    require({n for n in DENIALS if n.startswith(key + "_")} <= nodes, f"{key}: guard missing")
    shapes = nodes.copy()
    plane = root.find(D + "BPMNDiagram/" + D + "BPMNPlane")
    require(plane is not None, f"{key}: missing DI")
    plane_id = key
    lanes = None
    if key == "M00":
        co = root.find(B + "collaboration")
        require(co is not None, "missing collaboration")
        for child in co:
            require(child.tag in ALLOWED_COLLABORATION_CHILDREN,
                    f"{key}: unsupported BPMN collaboration element {child.tag}")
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
    check_di_geometry(plane, shapes, flows, key, by_id, lanes=lanes, require_lane_header=False)
    return nodes


def _rust_contiguous_attributes(lines, idx):
    """Collect only attribute lines directly attached above a Rust fn declaration."""
    attrs = []
    bracket_depth = 0
    i = idx - 1
    while i >= 0:
        stripped = lines[i].strip()
        if not stripped or stripped.startswith("//"):
            i -= 1
            continue
        if bracket_depth > 0:
            attrs.append(stripped)
            bracket_depth += stripped.count("]") - stripped.count("[")
            i -= 1
            continue
        if stripped.startswith("#[") and stripped.endswith("]"):
            attrs.append(stripped)
            i -= 1
            continue
        if stripped.endswith("]"):
            bracket_depth = stripped.count("]") - stripped.count("[")
            if bracket_depth > 0 or stripped.startswith("#["):
                attrs.append(stripped)
                i -= 1
                continue
        break
    return "\n".join(attrs)


@functools.lru_cache(maxsize=None)
def _python_function_defs(path_str):
    source = Path(path_str).read_text(encoding="utf-8")
    tree = ast.parse(source, filename=path_str)
    defs = {}

    def visit_scope(body):
        for node in body:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                defs[(node.lineno, node.name)] = True
            elif isinstance(node, ast.ClassDef):
                visit_scope(node.body)

    visit_scope(tree.body)
    return defs


def _mask_rust_code_lines(source):
    """Replace Rust comments and string/raw-string literals with spaces, preserving newlines."""
    out = []
    n = len(source)
    i = 0
    block_depth = 0
    while i < n:
        ch = source[i]
        if block_depth > 0:
            if ch == "/" and i + 1 < n and source[i + 1] == "*":
                block_depth += 1
                out.append("  ")
                i += 2
            elif ch == "*" and i + 1 < n and source[i + 1] == "/":
                block_depth -= 1
                out.append("  ")
                i += 2
            else:
                out.append("\n" if ch == "\n" else " ")
                i += 1
            continue
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            block_depth = 1
            out.append("  ")
            i += 2
            continue
        # Char / byte-char literals (distinct from Rust lifetimes like 'a / 'static)
        is_ident_prev = i > 0 and (source[i - 1].isalnum() or source[i - 1] == "_")
        if not is_ident_prev and (ch == "'" or (ch == "b" and i + 1 < n and source[i + 1] == "'")):
            q = i + 1 if ch == "b" else i
            if q + 2 < n and source[q + 1] == "\\":
                end_q = source.find("'", q + 3)
                nl = source.find("\n", q + 1)
                if end_q != -1 and (nl == -1 or end_q < nl) and end_q - q <= 12:
                    out.append(" " * (end_q + 1 - i))
                    i = end_q + 1
                    continue
            elif q + 2 < n and source[q + 1] not in ("'", "\n") and source[q + 2] == "'":
                out.append(" " * (q + 3 - i))
                i = q + 3
                continue
        # Raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_start = None
        if not is_ident_prev:
            if ch in ("b", "c") and i + 1 < n and source[i + 1] == "r":
                raw_start = i + 2
            elif ch == "r":
                raw_start = i + 1
        if raw_start is not None:
            j = raw_start
            while j < n and source[j] == "#":
                j += 1
            if j < n and source[j] == '"':
                hashes = j - raw_start
                closing = '"' + ("#" * hashes)
                out.append(" " * (j + 1 - i))
                i = j + 1
                while i < n:
                    if source.startswith(closing, i):
                        out.append(" " * len(closing))
                        i += len(closing)
                        break
                    out.append("\n" if source[i] == "\n" else " ")
                    i += 1
                continue
        # Normal or byte/c-string literal
        if ch == '"' or (not is_ident_prev and ch in ("b", "c") and i + 1 < n and source[i + 1] == '"'):
            if ch != '"':
                out.append(" ")
                i += 1
            out.append(" ")
            i += 1
            while i < n:
                c = source[i]
                if c == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if source[i + 1] == "\n" else " ")
                    i += 2
                elif c == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if c == "\n" else " ")
                    i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out).splitlines()


RUST_FN_DECL = re.compile(
    r"^\s*(?:(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(?:(?:default|const|async|unsafe)\s+)*"
    r"(?:extern\s+(?:\"[^\"]+\"\s+)?)?)fn\s+(\w+)\s*(?:<[^>]*>)?\s*\("
)


@functools.lru_cache(maxsize=None)
def _rust_masked_lines(path_str):
    return _mask_rust_code_lines(Path(path_str).read_text(encoding="utf-8"))


@functools.lru_cache(maxsize=None)
def _rust_fn_defs(path_str):
    masked = _rust_masked_lines(path_str)
    defs = {}
    for lineno, line in enumerate(masked, start=1):
        m = RUST_FN_DECL.match(line)
        if m:
            defs[(lineno, m.group(1))] = True
    return defs


RUST_TEST_ATTR = re.compile(r"^(?:[\w]+::)*test(?:\s*\(|$)")


def _rust_top_level_attrs(attrs_text):
    """Extract only top-level outer attribute bodies `#[...]` (ignoring nested tokens like stringify!(#[test]))."""
    bodies = []
    n = len(attrs_text)
    i = 0
    while i < n:
        if attrs_text[i] == "#" and i + 1 < n and attrs_text[i + 1] == "[":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if attrs_text[j] == "[":
                    depth += 1
                elif attrs_text[j] == "]":
                    depth -= 1
                j += 1
            if depth == 0:
                bodies.append(attrs_text[i + 2 : j - 1].strip())
                i = j
                continue
        i += 1
    return bodies


TS_REGEX_PREV_TOKENS = {
    "(", "[", "{", ",", ";", ":", "?", "=", "!", "&", "|", "^", "~", "+", "-", "*", "%", "<", ">", "=>",
    "return", "case", "throw", "typeof", "void", "delete", "in", "instanceof", "of", "new",
    "yield", "await", "else", "do",
}


def _mask_ts_code_lines(source):
    """Mask TS comments, quoted strings, regex literals, and nested template literals while tracking line entry state."""
    out = []
    line_in_noncode = [False]
    n = len(source)
    i = 0
    in_block = False
    in_line_comment = False
    in_quote = None
    last_sig_tok = None
    # Stack of active template literals: each frame is {"mode": "tpl"|"expr", "braces": int}
    tpl_stack = []

    def is_noncode():
        return in_block or in_quote is not None or (bool(tpl_stack) and tpl_stack[-1]["mode"] == "tpl")

    while i < n:
        ch = source[i]
        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
                out.append("\n")
                line_in_noncode.append(is_noncode())
            else:
                out.append(" ")
            i += 1
            continue
        if in_block:
            if ch == "*" and i + 1 < n and source[i + 1] == "/":
                in_block = False
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                line_in_noncode.append(is_noncode())
                i += 1
            else:
                out.append(" ")
                i += 1
            continue
        if in_quote is not None:
            if ch == "\\" and i + 1 < n:
                nxt = source[i + 1]
                out.append(" ")
                if nxt == "\n":
                    out.append("\n")
                    line_in_noncode.append(is_noncode())
                else:
                    out.append(" ")
                i += 2
            elif ch == in_quote:
                in_quote = None
                last_sig_tok = "LIT"
                out.append(" ")
                i += 1
            elif ch == "\n":
                in_quote = None
                last_sig_tok = "LIT"
                out.append("\n")
                line_in_noncode.append(is_noncode())
                i += 1
            else:
                out.append(" ")
                i += 1
            continue
        if tpl_stack and tpl_stack[-1]["mode"] == "tpl":
            if ch == "\\" and i + 1 < n:
                nxt = source[i + 1]
                out.append(" ")
                if nxt == "\n":
                    out.append("\n")
                    line_in_noncode.append(is_noncode())
                else:
                    out.append(" ")
                i += 2
            elif ch == "`":
                tpl_stack.pop()
                last_sig_tok = "LIT"
                out.append(" ")
                i += 1
            elif ch == "$" and i + 1 < n and source[i + 1] == "{":
                tpl_stack[-1]["mode"] = "expr"
                tpl_stack[-1]["braces"] = 0
                last_sig_tok = "{"
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                line_in_noncode.append(is_noncode())
                i += 1
            else:
                out.append(" ")
                i += 1
            continue
        # Normal code or template ${...} expression mode
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            in_line_comment = True
            out.append("  ")
            i += 2
            continue
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            in_block = True
            out.append("  ")
            i += 2
            continue
        if ch == "/" and (last_sig_tok is None or last_sig_tok in TS_REGEX_PREV_TOKENS):
            # JS/TS regex literal /.../flags (handles escaped chars and [...] character classes)
            out.append(" ")
            i += 1
            in_class = False
            while i < n:
                rc = source[i]
                if rc == "\\" and i + 1 < n and source[i + 1] != "\n":
                    out.append("  ")
                    i += 2
                elif rc == "\n":
                    break
                elif rc == "[" and not in_class:
                    in_class = True
                    out.append(" ")
                    i += 1
                elif rc == "]" and in_class:
                    in_class = False
                    out.append(" ")
                    i += 1
                elif rc == "/" and not in_class:
                    out.append(" ")
                    i += 1
                    while i < n and source[i].isalpha():
                        out.append(" ")
                        i += 1
                    break
                else:
                    out.append(" ")
                    i += 1
            last_sig_tok = "LIT"
            continue
        if ch in ("'", '"'):
            in_quote = ch
            out.append(" ")
            i += 1
            continue
        if ch == "`":
            tpl_stack.append({"mode": "tpl", "braces": 0})
            out.append(" ")
            i += 1
            continue
        if tpl_stack and tpl_stack[-1]["mode"] == "expr":
            if ch == "{":
                tpl_stack[-1]["braces"] += 1
                last_sig_tok = "{"
                out.append(ch)
                i += 1
                continue
            elif ch == "}":
                if tpl_stack[-1]["braces"] > 0:
                    tpl_stack[-1]["braces"] -= 1
                    last_sig_tok = "}"
                    out.append(ch)
                    i += 1
                    continue
                else:
                    tpl_stack[-1]["mode"] = "tpl"
                    out.append(" ")
                    i += 1
                    continue
        if ch.isalpha() or ch in ("_", "$"):
            j = i + 1
            while j < n and (source[j].isalnum() or source[j] in ("_", "$")):
                j += 1
            word = source[i:j]
            last_sig_tok = word
            out.append(word)
            i = j
            continue
        if ch.isdigit():
            j = i + 1
            while j < n and (source[j].isalnum() or source[j] in (".", "_")):
                j += 1
            last_sig_tok = "NUM"
            out.append(source[i:j])
            i = j
            continue
        if ch == "=" and i + 1 < n and source[i + 1] == ">":
            last_sig_tok = "=>"
            out.append("=>")
            i += 2
            continue
        if ch in ("+", "-") and i + 1 < n and source[i + 1] == ch:
            last_sig_tok = ch + ch
            out.append(ch + ch)
            i += 2
            continue
        if not ch.isspace():
            last_sig_tok = ch
        out.append(ch)
        if ch == "\n":
            line_in_noncode.append(is_noncode())
        i += 1
    return "".join(out).splitlines(), line_in_noncode


@functools.lru_cache(maxsize=None)
def _ts_masked_file(path_str):
    return _mask_ts_code_lines(Path(path_str).read_text(encoding="utf-8"))


SH_FN_DECL = re.compile(r"^\s*(?:function\s+)?(\w+)\s*\(\s*\)\s*\{?")


def _parse_sh_heredoc_delim(line, pos):
    """Parse a POSIX heredoc delimiter word starting at pos, stripping quotes and escapes (allows empty ''/"" and mid-word #)."""
    n = len(line)
    while pos < n and line[pos] in (" ", "\t"):
        pos += 1
    if pos >= n or line[pos] in (";", "&", "|", "<", ">", "(", ")", "#"):
        return None, pos
    delim_chars = []
    saw_token = False
    while pos < n:
        c = line[pos]
        if c in (" ", "\t", ";", "&", "|", "<", ">", "(", ")"):
            break
        saw_token = True
        if c == "'":
            pos += 1
            while pos < n and line[pos] != "'":
                delim_chars.append(line[pos])
                pos += 1
            if pos < n and line[pos] == "'":
                pos += 1
        elif c == '"':
            pos += 1
            while pos < n and line[pos] != '"':
                if line[pos] == "\\" and pos + 1 < n and line[pos + 1] in ('"', "\\", "$", "`"):
                    delim_chars.append(line[pos + 1])
                    pos += 2
                else:
                    delim_chars.append(line[pos])
                    pos += 1
            if pos < n and line[pos] == '"':
                pos += 1
        elif c == "\\" and pos + 1 < n:
            delim_chars.append(line[pos + 1])
            pos += 2
        else:
            delim_chars.append(c)
            pos += 1
    return ("".join(delim_chars) if saw_token else None), pos


def _scan_sh_fn_defs(source):
    """Scan POSIX shell source for real function defs, skipping quotes, comments, and heredoc queues."""
    lines = source.splitlines()
    defs = {}
    heredoc_queue = deque()
    in_sq = False
    in_dq = False
    line_continued = False
    for lineno, line in enumerate(lines, start=1):
        if heredoc_queue and not in_sq and not in_dq and not line_continued:
            delim, strip_tabs = heredoc_queue[0]
            candidate = line.lstrip("\t") if strip_tabs else line
            if candidate == delim:
                heredoc_queue.popleft()
            continue
        started_in_quote = in_sq or in_dq
        unquoted = []
        n = len(line)
        i = 0
        commented = False
        while i < n:
            ch = line[i]
            if in_sq:
                if ch == "'":
                    in_sq = False
                unquoted.append(" ")
                i += 1
                continue
            if in_dq:
                if ch == "\\" and i + 1 < n:
                    unquoted.append("  ")
                    i += 2
                    continue
                if ch == '"':
                    in_dq = False
                unquoted.append(" ")
                i += 1
                continue
            if ch == "\\" and i + 1 < n:
                unquoted.append(ch)
                unquoted.append(line[i + 1])
                i += 2
                continue
            if ch == "'":
                in_sq = True
                unquoted.append(" ")
                i += 1
                continue
            if ch == '"':
                in_dq = True
                unquoted.append(" ")
                i += 1
                continue
            if ch == "#" and (i == 0 or line[i - 1] in (" ", "\t", ";", "&", "|", "(", ")")):
                commented = True
                break
            if ch == "<" and i + 1 < n and line[i + 1] == "<":
                # Ignore <<< herestrings
                if i + 2 < n and line[i + 2] == "<":
                    unquoted.append("<<<")
                    i += 3
                    continue
                j = i + 2
                strip_tabs = False
                if j < n and line[j] == "-":
                    strip_tabs = True
                    j += 1
                delim, end_pos = _parse_sh_heredoc_delim(line, j)
                if delim is not None:
                    heredoc_queue.append((delim, strip_tabs))
                    unquoted.append(" " * (end_pos - i))
                    i = end_pos
                    continue
            unquoted.append(ch)
            i += 1
        code_line = "".join(unquoted)
        if not started_in_quote and not line_continued:
            m = SH_FN_DECL.match(code_line)
            if m:
                defs[(lineno, m.group(1))] = True
        # Check trailing unescaped backslash line continuation outside quotes/comments
        if not in_sq and not in_dq and not commented:
            bs = 0
            k = len(code_line) - 1
            while k >= 0 and code_line[k] == "\\":
                bs += 1
                k -= 1
            line_continued = (bs % 2) == 1
        else:
            line_continued = False
    return defs


@functools.lru_cache(maxsize=None)
def _sh_fn_defs(path_str):
    return _scan_sh_fn_defs(Path(path_str).read_text(encoding="utf-8"))


def _is_test_anchor(path, lines, idx, symbol):
    line = lines[idx]
    if path.suffix == ".rs":
        if (idx + 1, symbol) not in _rust_fn_defs(str(path)):
            return False
        masked = _rust_masked_lines(str(path))
        fn_prefix = masked[idx].split("fn", 1)[0]
        attrs = _rust_contiguous_attributes(masked, idx) + "\n" + fn_prefix
        return any(RUST_TEST_ATTR.match(body) for body in _rust_top_level_attrs(attrs))
    if path.suffix == ".py":
        return (idx + 1, symbol) in _python_function_defs(str(path)) and symbol.startswith("test_")
    if path.suffix == ".ts":
        masked_lines, line_in_noncode = _ts_masked_file(str(path))
        if idx < len(line_in_noncode) and line_in_noncode[idx]:
            return False
        code_line = masked_lines[idx] if idx < len(masked_lines) else ""
        if re.match(r"^\s*(?:it|test)\(\s*", code_line) is None:
            return False
        return re.search(r"^\s*(?:it|test)\(\s*[\"']" + re.escape(symbol) + r"[\"']\s*,", line) is not None
    if path.suffix == ".sh":
        return (idx + 1, symbol) in _sh_fn_defs(str(path)) and symbol.startswith("test_")
    return False


def _matches_anchor(path, lines, idx, symbol, role):
    line = lines[idx]
    if path.suffix == ".py":
        require(re.fullmatch(r"\w+", symbol) is not None, f"invalid Python symbol {symbol}")
        return (idx + 1, symbol) in _python_function_defs(str(path))
    if path.suffix == ".ts":
        masked_lines, line_in_noncode = _ts_masked_file(str(path))
        if idx < len(line_in_noncode) and line_in_noncode[idx]:
            return False
        code_line = masked_lines[idx] if idx < len(masked_lines) else ""
        if role == "test":
            if re.match(r"^\s*(?:it|test)\(\s*", code_line) is None:
                return False
            pat = r"^\s*(?:it|test)\(\s*[\"']" + re.escape(symbol) + r"[\"']\s*,"
            return re.search(pat, line) is not None
        require(re.fullmatch(r"\w+", symbol) is not None, f"invalid TS source symbol {symbol}")
        if symbol in TS_NON_DECL_KEYWORDS:
            return False
        if re.search(r"\)\s*;\s*$", code_line):
            return False
        kw_decl = (
            r"^\s*(?:export\s+)?(?:(?:public|private|protected|static|async)\s+|function\s+)+"
            + re.escape(symbol) + r"\s*(?:<[^>()]*>)?\s*\("
        )
        if re.search(kw_decl, code_line) is not None:
            return True
        method_m = re.match(
            r"^\s*" + re.escape(symbol) + r"\s*(?:<[^>()]*>)?\s*\(([^)]*)\)\s*(?::\s*[^=;]+)?\s*\{",
            code_line,
        )
        if method_m is not None:
            params = method_m.group(1)
            if (
                params.count("(") == params.count(")")
                and not re.search(r"\b(?:instanceof|in|typeof|function)\b|===|!==|==|!=|&&|\|\|", params)
            ):
                return True
        return False
    if path.suffix == ".rs":
        require(re.fullmatch(r"\w+", symbol) is not None, f"invalid Rust symbol {symbol}")
        return (idx + 1, symbol) in _rust_fn_defs(str(path))
    if path.suffix == ".sh":
        require(re.fullmatch(r"\w+", symbol) is not None, f"invalid shell symbol {symbol}")
        return (idx + 1, symbol) in _sh_fn_defs(str(path))
    return False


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
        src_link, test_link = links
        require(src_link != test_link, f"{match[1]}: source and test anchors must be distinct")
        for role, (symbol, rel, number) in (("source", src_link), ("test", test_link)):
            path = (ROOT / rel).resolve()
            require(ROOT in path.parents and path.suffix in {".rs", ".py", ".sh", ".ts"}, "invalid path")
            lines = path.read_text(encoding="utf-8").splitlines()
            n = int(number)
            require(1 <= n <= len(lines) and _matches_anchor(path, lines, n - 1, symbol, role),
                    f"{match[1]}: stale link ({role}) {rel}:{n} ({symbol})")
            is_test = _is_test_anchor(path, lines, n - 1, symbol)
            if role == "test":
                require(is_test, f"{match[1]}: test column is not a test declaration {rel}:{n} ({symbol})")
            else:
                require(not is_test, f"{match[1]}: source column points to a test {rel}:{n} ({symbol})")
        covered.add(match[1])
        rows += 1
    missing = CRITICAL_TRACES - covered
    require(not missing, f"missing AS-IS traces: {sorted(missing)}")
    return rows


def check_master_collaboration(root, expected_processes):
    key = "EngramRepoCompleto"
    require(root.tag == B + "definitions", f"{key}: not BPMN")
    for child in root:
        require(child.tag in ALLOWED_DEFINITIONS_CHILDREN,
                f"{key}: unsupported BPMN definitions element {child.tag}")
    ids = [el.get("id") for el in root.iter() if "id" in el.attrib]
    require(all(ids) and len(ids) == len(set(ids)), f"{key}: duplicate or empty ID")
    by_id = {el.get("id"): el for el in root.iter() if "id" in el.attrib}
    co = root.find(B + "collaboration")
    require(co is not None and co.get("id") == key, f"{key}: missing collaboration")
    for child in co:
        require(child.tag in ALLOWED_COLLABORATION_CHILDREN,
                f"{key}: unsupported BPMN collaboration element {child.tag}")
    participants = {p.get("id"): p.get("processRef") for p in co.findall(B + "participant")}
    require(len(participants) == MASTER_PARTICIPANT_COUNT and all(participants.values()),
            f"{key}: expected {MASTER_PARTICIPANT_COUNT} wired participants")
    require(participants == MASTER_PARTICIPANTS,
            f"{key}: unexpected participant/process mapping {participants}")
    processes = {p.get("id"): p for p in root.findall(B + "process")}
    require(set(participants.values()) == set(processes.keys()), f"{key}: participant/process mismatch")

    stores = {s.get("id") for s in root.findall(B + "dataStore")}
    require(len(stores) == MASTER_DATA_STORE_COUNT,
            f"{key}: expected {MASTER_DATA_STORE_COUNT} data stores")

    shapes = set(participants.keys())
    flows = set()
    node_to_participant = {}
    node_tag = {}
    proc_graphs = {}
    referenced_procs = set()
    referenced_stores = set()
    all_lanes = []
    proc_ref_pat = re.compile(r"\bP(?:0[1-9]|1[0-9]|2[0-9])\b")

    for part_id, proc_id in participants.items():
        process = processes[proc_id]
        nodes, p_flows, starts, edges = check_process(process)
        proc_graphs[proc_id] = (nodes, starts, edges)
        lanes = process.findall(".//" + B + "lane")
        require(lanes, f"{key}/{proc_id}: missing lanes")
        all_lanes.extend(lanes)
        require(Counter(x.text for lane in lanes for x in lane.findall(B + "flowNodeRef"))
                == Counter(nodes), f"{key}/{proc_id}: lane coverage")
        for el in process:
            if el.tag in NODES:
                nid = el.attrib["id"]
                node_to_participant[nid] = part_id
                node_tag[nid] = el.tag
                referenced_procs.update(proc_ref_pat.findall(el.get("name", "")))
        shapes.update(nodes)
        shapes.update(l.attrib["id"] for l in lanes)
        flows.update(p_flows)

        refs = process.findall(B + "dataStoreReference")
        ref_ids = {r.attrib["id"] for r in refs}
        actual_refs = {}
        for r in refs:
            ds_id = r.get("dataStoreRef")
            require(ds_id in stores, f"{key}/{proc_id}: unknown dataStoreRef {ds_id}")
            referenced_stores.add(ds_id)
            actual_refs[r.attrib["id"]] = ds_id
        require(actual_refs == MASTER_DATA_STORE_REFS.get(proc_id, {}),
                f"{key}/{proc_id}: unexpected dataStoreRef mapping {actual_refs}")
        shapes.update(ref_ids)
        associated_refs = set()
        assoc_pairs = Counter()
        for assoc in process.findall(B + "association"):
            src, tgt = assoc.get("sourceRef"), assoc.get("targetRef")
            require(src in nodes and tgt in ref_ids, f"{key}/{proc_id}: invalid data store association")
            associated_refs.add(tgt)
            assoc_pairs[(src, tgt)] += 1
            flows.add(assoc.attrib["id"])
        require(associated_refs == ref_ids,
                f"{key}/{proc_id}: unassociated dataStoreReference {sorted(ref_ids - associated_refs)}")
        require(assoc_pairs == MASTER_ASSOCIATIONS.get(proc_id, Counter()),
                f"{key}/{proc_id}: unexpected data store associations {dict(assoc_pairs)}")

    require(len(all_lanes) == MASTER_LANE_COUNT,
            f"{key}: expected {MASTER_LANE_COUNT} lanes, found {len(all_lanes)}")
    require(referenced_stores == stores,
            f"{key}: unused dataStore {sorted(stores - referenced_stores)}")

    # Enforce complete 3-way component isolation and MCP auth dominance in Proc_Edge
    edge_nodes, edge_starts, edge_edges = proc_graphs["Proc_Edge"]
    require({"ME_allow"} <= edge_nodes, f"{key}: guard missing")
    require(
        edge_nodes == (MASTER_EDGE_BOOT_NODES | MASTER_EDGE_MCP_NODES | MASTER_EDGE_REALTIME_NODES),
        f"{key}/Proc_Edge: unexpected edge node inventory",
    )
    require(
        all((a in MASTER_EDGE_REALTIME_NODES) == (b in MASTER_EDGE_REALTIME_NODES) for a, b in edge_edges),
        f"{key}/Proc_Edge: realtime subscribe component must stay completely isolated from MCP/boot flows",
    )
    require(
        all((a in MASTER_EDGE_BOOT_NODES) == (b in MASTER_EDGE_BOOT_NODES) for a, b in edge_edges),
        f"{key}/Proc_Edge: runtime boot/CLI component must stay isolated from MCP/realtime flows",
    )
    bypass_edge_authz = reachable(edge_starts, [(a, b) for a, b in edge_edges if "ME_authz" not in (a, b)])
    require(
        not ({"ME_allow", "ME_dispatch", "ME_deny", "ME_join", "ME_respond"} & bypass_edge_authz),
        f"{key}/Proc_Edge: ME_authz must dominate ME_allow and downstream MCP handling",
    )
    bypass_edge_allow = reachable(edge_starts, [(a, b) for a, b in edge_edges if "ME_allow" not in (a, b)])
    require(
        not ({"ME_dispatch", "ME_deny", "ME_join", "ME_respond"} & bypass_edge_allow),
        f"{key}/Proc_Edge: ME_allow must dominate ME_dispatch, ME_deny, ME_join, and ME_respond",
    )
    bypass_edge_join = reachable(edge_starts, [(a, b) for a, b in edge_edges if "ME_join" not in (a, b)])
    require("ME_respond" not in bypass_edge_join,
            f"{key}/Proc_Edge: ME_join must dominate ME_respond")
    edge_join_sources = {a for a, b in edge_edges if b == "ME_join"}
    require(edge_join_sources == {"ME_dispatch", "ME_deny"},
            f"{key}/Proc_Edge: ME_join must converge exclusively from ME_dispatch and ME_deny")

    # Enforce strict synchronous Core causality and 2-way background isolation in Proc_Core
    core_nodes, core_starts, core_edges = proc_graphs["Proc_Core"]
    required_core = {"MK_route", "MK_domain_pick", "MK_domain_join", "MK_result"} | MASTER_CORE_DOMAIN_TASKS | MASTER_CORE_BG_NODES
    require(required_core <= core_nodes, f"{key}/Proc_Core: missing required core router nodes")
    require(by_id["MK_domain_pick"].tag == B + "exclusiveGateway"
            and by_id["MK_domain_pick"].get("gatewayDirection") == "Diverging",
            f"{key}/Proc_Core: MK_domain_pick must be a diverging exclusiveGateway")
    require(by_id["MK_domain_join"].tag == B + "exclusiveGateway"
            and by_id["MK_domain_join"].get("gatewayDirection") == "Converging",
            f"{key}/Proc_Core: MK_domain_join must be a converging exclusiveGateway")
    bypass_route = reachable(core_starts, [(a, b) for a, b in core_edges if "MK_route" not in (a, b)])
    require(not ({"MK_domain_pick", "MK_domain_join", "MK_result"} & bypass_route),
            f"{key}/Proc_Core: MK_route must dominate synchronous domain dispatch and MK_result")
    bypass_pick = reachable(core_starts, [(a, b) for a, b in core_edges if "MK_domain_pick" not in (a, b)])
    require(not ({"MK_domain_join", "MK_result"} & bypass_pick),
            f"{key}/Proc_Core: MK_domain_pick must dominate MK_domain_join and MK_result")
    bypass_join = reachable(core_starts, [(a, b) for a, b in core_edges if "MK_domain_join" not in (a, b)])
    require("MK_result" not in bypass_join,
            f"{key}/Proc_Core: MK_domain_join must dominate MK_result")
    require(
        all((a in MASTER_CORE_BG_NODES) == (b in MASTER_CORE_BG_NODES) for a, b in core_edges),
        f"{key}/Proc_Core: background embedding worker must stay completely isolated from synchronous router",
    )
    pick_targets = {b for a, b in core_edges if a == "MK_domain_pick"}
    join_sources = {a for a, b in core_edges if b == "MK_domain_join"}
    require(pick_targets == MASTER_CORE_DOMAIN_TASKS and join_sources == MASTER_CORE_DOMAIN_TASKS,
            f"{key}/Proc_Core: MK_domain_pick/join must fan out and converge across all 5 domains")
    for domain_task in MASTER_CORE_DOMAIN_TASKS:
        in_nodes = Counter(a for a, b in core_edges if b == domain_task)
        out_nodes = Counter(b for a, b in core_edges if a == domain_task)
        require(in_nodes == Counter({"MK_domain_pick": 1}) and out_nodes == Counter({"MK_domain_join": 1}),
                f"{key}/Proc_Core: domain task {domain_task} must only connect MK_domain_pick -> MK_domain_join")
    require("MK_result" in reachable({"MK_domain_join"}, core_edges),
            f"{key}/Proc_Core: MK_domain_join must reach MK_result")

    # Enforce exact gateway kinds/directions and exact sequenceFlow multiplicity/inventory across all 5 master pools
    for proc_id, expected_gws in MASTER_GATEWAYS.items():
        actual_gws = {
            el.attrib["id"]: el.get("gatewayDirection")
            for el in processes[proc_id].findall(B + "exclusiveGateway")
        }
        require(actual_gws == expected_gws,
                f"{key}/{proc_id}: unexpected exclusiveGateway inventory {actual_gws}")
        _, _, p_edges = proc_graphs[proc_id]
        require(Counter(p_edges) == MASTER_PROCESS_FLOWS[proc_id],
                f"{key}/{proc_id}: unexpected sequenceFlow inventory {dict(Counter(p_edges))}")

    # Cross-pool message flows: strict OMG BPMN 2.0.2 directional endpoints, denial isolation, and exact contract
    messages = co.findall(B + "messageFlow")
    require(messages, f"{key}: missing cross-pool message flows")
    mf_pairs = Counter()
    denial_sources = {"ME_deny", "M00_reject"}
    for m in messages:
        src, tgt = m.get("sourceRef"), m.get("targetRef")
        require(src in node_to_participant and tgt in node_to_participant,
                f"{key}: dangling messageFlow {m.get('id')}")
        require(node_to_participant[src] != node_to_participant[tgt],
                f"{key}: messageFlow {m.get('id')} must cross participants")
        require(node_tag[src] in MESSAGE_FLOW_SOURCE_TAGS
                and node_tag[tgt] in MESSAGE_FLOW_TARGET_TAGS,
                f"{key}: messageFlow {m.get('id')} has invalid directional BPMN endpoint")
        require(src not in denial_sources and not src.endswith(("_act", "_stop")),
                f"{key}: denial node {src} cannot emit cross-pool messageFlow {m.get('id')}")
        mf_pairs[(src, tgt)] += 1
        flows.add(m.attrib["id"])

    require(mf_pairs == MASTER_MESSAGE_FLOWS,
            f"{key}: unexpected cross-pool messageFlow inventory {dict(mf_pairs)}")
    missing_refs = expected_processes - referenced_procs
    require(not missing_refs, f"{key}: missing process references {sorted(missing_refs)}")

    plane = root.find(D + "BPMNDiagram/" + D + "BPMNPlane")
    require(plane is not None and plane.get("bpmnElement") == key, f"{key}: wrong or missing DI plane")
    check_di_geometry(plane, shapes, flows, key, by_id, lanes=all_lanes, require_lane_header=True)
    return set(node_to_participant.keys())


def main():
    nodes = {}
    for folder, prefix, count in (("as-is", "P", AS_IS_PROCESS_COUNT), ("to-be", "T", TO_BE_PROCESS_COUNT)):
        required = {f"{prefix}{i:02}" for i in range(1, count + 1)}
        if prefix == "P":
            required.add("M00")
        require({p.stem for p in (ARCH / folder).glob("*.bpmn")} == required, folder + ": inventory")
        for key in sorted(required):
            path = ARCH / folder / (key + ".bpmn")
            nodes[key] = check_xml(ET.parse(path).getroot(), key)
    master_nodes = check_master_collaboration(
        ET.parse(ARCH / MASTER_FILE).getroot(),
        {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)},
    )
    nodes["EngramRepoCompleto"] = master_nodes
    rows = check_matrix((ARCH / "rastreabilidade.md").read_text(encoding="utf-8"), nodes)
    print(f"BPMN: {len(nodes)} models; {sum(map(len, nodes.values()))} nodes; {rows} trace links OK")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, ET.ParseError, OSError) as error:
        sys.exit(f"BPMN: {error}")
