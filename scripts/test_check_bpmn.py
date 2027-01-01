"""Exercise negative cases without mutating the reviewed diagrams."""

import unittest
from pathlib import Path
from unittest import mock
import xml.etree.ElementTree as ET

if __package__:
    from .check_bpmn import (
        ARCH, AS_IS_PROCESS_COUNT, B, D, MASTER_FILE, RUST_FN_DECL,
        _mask_rust_code_lines, _mask_ts_code_lines, _rust_fn_defs, _rust_masked_lines,
        _scan_sh_fn_defs, _sh_fn_defs, _ts_masked_file,
        check_master_collaboration, check_matrix, check_xml,
    )
else:
    from check_bpmn import (
        ARCH, AS_IS_PROCESS_COUNT, B, D, MASTER_FILE, RUST_FN_DECL,
        _mask_rust_code_lines, _mask_ts_code_lines, _rust_fn_defs, _rust_masked_lines,
        _scan_sh_fn_defs, _sh_fn_defs, _ts_masked_file,
        check_master_collaboration, check_matrix, check_xml,
    )


class BpmnChecks(unittest.TestCase):
    def setUp(self):
        self.root = ET.parse(ARCH / "as-is/P01.bpmn").getroot()

    def element(self, key):
        return self.root.find(f".//*[@id='{key}']")

    def test_documented_bpmn_checks_match_local_ci(self):
        guide = (ARCH / "README.md").read_text(encoding="utf-8")
        local = (ARCH.parent.parent / "scripts/ci.sh").read_text(encoding="utf-8")
        for script in ("test_check_bpmn.py", "check_bpmn.py"):
            self.assertIn(f"python3 scripts/{script}", guide)
            self.assertIn(f'python3 "$SCRIPT_DIR/{script}"', local)
        self.assertIn("apenas no `make ci` local", guide)

    def test_invalid_default(self):
        self.element("P01_allow").set("default", "P01_f0")
        with self.assertRaisesRegex(ValueError, "default"):
            check_xml(self.root, "P01")

    def test_branch_cannot_approve_by_default(self):
        gate = self.element("P01_allow")
        denial = self.element(gate.get("default"))
        denial.set("name", "Sim")
        for ref in gate.findall(B + "outgoing"):
            if ref.text != denial.get("id"):
                self.element(ref.text).set("name", "Não")
        with self.assertRaisesRegex(ValueError, "unsafe default"):
            check_xml(self.root, "P01")

    def test_dangling_edge(self):
        self.element("P01_f0").set("targetRef", "P02_start")
        with self.assertRaisesRegex(ValueError, "cross-process"):
            check_xml(self.root, "P01")

    def test_duplicate_id(self):
        self.element("P01_auth").set("id", "P01_parse")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            check_xml(self.root, "P01")

    def test_error_boundary(self):
        self.element("P01_parse_err").set("attachedToRef", "P01_start")
        with self.assertRaisesRegex(ValueError, "boundary"):
            check_xml(self.root, "P01")

    def test_missing_di(self):
        plane = self.root.find(".//" + D + "BPMNPlane")
        plane.remove(plane.find(D + "BPMNEdge"))
        with self.assertRaisesRegex(ValueError, "coverage"):
            check_xml(self.root, "P01")

    def test_swapped_participant(self):
        root = ET.parse(ARCH / "as-is/M00.bpmn").getroot()
        root.find(".//" + B + "messageFlow").set("sourceRef", "Server")
        with self.assertRaisesRegex(ValueError, "request/reply"):
            check_xml(root, "M00")

    def test_unrelated_store(self):
        root = ET.parse(ARCH / "as-is/M00.bpmn").getroot()
        root.find(".//" + B + "association").set("sourceRef", "M00_reject")
        with self.assertRaisesRegex(ValueError, "SQLite association"):
            check_xml(root, "M00")

    def test_missing_critical_row(self):
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        reduced = "\n".join(line for line in text.splitlines() if "P02_recover" not in line)
        nodes = {path.stem: check_xml(ET.parse(path).getroot(), path.stem)
                 for path in (ARCH / "as-is").glob("P*.bpmn")}
        with self.assertRaisesRegex(ValueError, "missing AS-IS traces.*P02_recover"):
            check_matrix(reduced, nodes)

    def test_stored_target_grant_precedes_exposure_on_both_dedup_paths(self):
        nodes = check_xml(ET.parse(ARCH / "as-is/P02.bpmn").getroot(), "P02")
        self.assertLessEqual({"P02_semantic_grant", "P02_hash_grant"}, nodes)
        for gate, source, target in (("P02_semantic_grant", "P02_semantic", "P02_reject"),
                                     ("P02_hash_grant", "P02_hash", "P02_conflict")):
            for origin in (source, gate + "_act"):
                with self.subTest(gate=gate, bypass_from=origin):
                    # Bypass the gate or continue after its denial.
                    root = ET.parse(ARCH / "as-is/P02.bpmn").getroot()
                    process = root.find(B + "process")
                    ET.SubElement(process, B + "sequenceFlow",
                                  {"id": "P02_bypass", "sourceRef": origin, "targetRef": target})
                    for node, side in ((origin, "outgoing"), (target, "incoming")):
                        ET.SubElement(process.find(f"*[@id='{node}']"), B + side).text = "P02_bypass"
                    with self.assertRaisesRegex(ValueError, f"{gate}: target exposed"):
                        check_xml(root, "P02")
            with self.subTest(gate=gate, case="default"):
                root = ET.parse(ARCH / "as-is/P02.bpmn").getroot()
                gateway = root.find(f".//*[@id='{gate}']")
                allow = [x.text for x in gateway.findall(B + "outgoing")
                         if x.text != gateway.get("default")]
                gateway.set("default", allow[0])
                with self.assertRaisesRegex(ValueError, f"{gate}: unsafe default"):
                    check_xml(root, "P02")

    def test_changed_test_anchor(self):
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        text = text.replace("malformed_body_is_not_logged_but_rejection_status_is_unchanged",
                            "missing_test")
        with self.assertRaisesRegex(ValueError, "stale link"):
            check_matrix(text, {"P01": check_xml(self.root, "P01")})

    def test_master_collaboration_valid_and_covers_all_processes(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        nodes = check_master_collaboration(root, expected)
        self.assertGreaterEqual(len(nodes), 50)

    def test_master_collaboration_rejects_missing_process_reference(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        for el in root.iter(B + "task"):
            if "P22" in el.get("name", ""):
                el.set("name", el.attrib["name"].replace("P22", "P00"))
        with self.assertRaisesRegex(ValueError, "missing process references.*P22"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_removed_auth_guard(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        proc = root.find(f".//{B}process[@id='Proc_Edge']")
        # Remove ME_allow and rewire ME_authz directly to ME_dispatch (bypassing guard)
        for el in list(proc):
            if el.get("id") in {"ME_allow", "ME_deny", "ME_join", "ME_f6", "ME_f7", "ME_f8", "ME_f9", "ME_f10"}:
                proc.remove(el)
        authz = proc.find(f"{B}task[@id='ME_authz']")
        disp = proc.find(f"{B}task[@id='ME_dispatch']")
        resp = proc.find(f"{B}task[@id='ME_respond']")
        for el in (authz, disp, resp):
            for ch in list(el):
                if ch.tag in {B + "incoming", B + "outgoing"} and ch.text in {"ME_f5", "ME_f6", "ME_f8", "ME_f10"}:
                    el.remove(ch)
        f5 = proc.find(f"{B}sequenceFlow[@id='ME_f5']")
        f5.set("targetRef", "ME_dispatch")
        ET.SubElement(authz, B + "outgoing").text = "ME_f5"
        ET.SubElement(disp, B + "incoming").text = "ME_f5"
        ET.SubElement(disp, B + "outgoing").text = "ME_f10_direct"
        ET.SubElement(resp, B + "incoming").text = "ME_f10_direct"
        ET.SubElement(proc, B + "sequenceFlow", {"id": "ME_f10_direct", "sourceRef": "ME_dispatch", "targetRef": "ME_respond"})
        lane = proc.find(f".//{B}lane[@id='Lane_Auth']")
        for ref in list(lane.findall(B + "flowNodeRef")):
            if ref.text in {"ME_allow", "ME_deny", "ME_join"}:
                lane.remove(ref)
        with self.assertRaisesRegex(ValueError, "ME_allow: guard or target missing|guard missing"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_same_pool_message_flow(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        mf = root.find(".//" + B + "messageFlow")
        mf.set("targetRef", "MC_sdk_recv")
        with self.assertRaisesRegex(ValueError, "must cross participants"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_unsafe_default_on_auth_gateway(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        gw = root.find(".//*[@id='ME_allow']")
        allow = [x.text for x in gw.findall(B + "outgoing") if x.text != gw.get("default")]
        gw.set("default", allow[0])
        with self.assertRaisesRegex(ValueError, "unsafe default"):
            check_master_collaboration(root, expected)

    def test_new_process_denial_gateways_fail_closed(self):
        for proc_id, gate_id in (
            ("P10", "P10_idor"),
            ("P18", "P18_md_ws"),
            ("P21", "P21_eligible"),
            ("P22", "P22_dryrun"),
        ):
            with self.subTest(proc_id=proc_id, gate_id=gate_id):
                root = ET.parse(ARCH / f"as-is/{proc_id}.bpmn").getroot()
                gw = root.find(f".//*[@id='{gate_id}']")
                allow = [x.text for x in gw.findall(B + "outgoing") if x.text != gw.get("default")]
                gw.set("default", allow[0])
                with self.assertRaisesRegex(ValueError, "unsafe default"):
                    check_xml(root, proc_id)

    def test_stale_typescript_trace_anchor_is_rejected(self):
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        self.assertIn("sdks/typescript/src/client.ts#L145", text)
        broken = text.replace("`rpcCall`](../../sdks/typescript/src/client.ts#L145)",
                              "`missingMethod`](../../sdks/typescript/src/client.ts#L145)")
        nodes = {path.stem: check_xml(ET.parse(path).getroot(), path.stem)
                 for path in (ARCH / "as-is").glob("P*.bpmn")}
        with self.assertRaisesRegex(ValueError, "stale link.*client.ts"):
            check_matrix(broken, nodes)

    def test_master_collaboration_rejects_swapped_allow_and_deny_targets(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        proc = root.find(f".//{B}process[@id='Proc_Edge']")
        f6 = proc.find(f"{B}sequenceFlow[@id='ME_f6']")
        f9 = proc.find(f"{B}sequenceFlow[@id='ME_f9']")
        f6.set("targetRef", "ME_join")
        f9.set("targetRef", "ME_dispatch")
        disp = proc.find(f"{B}task[@id='ME_dispatch']")
        join = proc.find(f"{B}exclusiveGateway[@id='ME_join']")
        for el in (disp, join):
            for ch in list(el.findall(B + "incoming")):
                if ch.text in {"ME_f6", "ME_f9"}:
                    el.remove(ch)
        ET.SubElement(disp, B + "incoming").text = "ME_f9"
        ET.SubElement(join, B + "incoming").text = "ME_f6"
        with self.assertRaisesRegex(ValueError, "ME_allow: target exposed without a grant"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_edge_from_deny_to_dispatch(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        proc = root.find(f".//{B}process[@id='Proc_Edge']")
        ET.SubElement(proc, B + "sequenceFlow",
                      {"id": "ME_leak", "sourceRef": "ME_deny", "targetRef": "ME_dispatch"})
        ET.SubElement(proc.find(f"{B}task[@id='ME_deny']"), B + "outgoing").text = "ME_leak"
        ET.SubElement(proc.find(f"{B}task[@id='ME_dispatch']"), B + "incoming").text = "ME_leak"
        with self.assertRaisesRegex(ValueError, "ME_allow: target exposed without a grant"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_message_flow_to_gateway(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        mf = root.find(".//" + B + "messageFlow")
        mf.set("targetRef", "ME_allow")
        with self.assertRaisesRegex(ValueError, "invalid directional BPMN endpoint"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_removed_data_store_associations(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        plane = root.find(".//" + D + "BPMNPlane")
        removed = set()
        for proc in root.findall(B + "process"):
            for assoc in list(proc.findall(B + "association")):
                removed.add(assoc.attrib["id"])
                proc.remove(assoc)
        for edge in list(plane.findall(D + "BPMNEdge")):
            if edge.get("bpmnElement") in removed:
                plane.remove(edge)
        with self.assertRaisesRegex(ValueError, "unassociated dataStoreReference"):
            check_master_collaboration(root, expected)

    def test_rejects_negative_bounds_dimensions(self):
        bounds = self.root.find(".//{http://www.omg.org/spec/DD/20100524/DC}Bounds")
        bounds.set("width", "-10")
        with self.assertRaisesRegex(ValueError, "non-positive Bounds dimensions"):
            check_xml(self.root, "P01")

        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        mroot = ET.parse(ARCH / MASTER_FILE).getroot()
        mbounds = mroot.find(".//{http://www.omg.org/spec/DD/20100524/DC}Bounds")
        mbounds.set("width", "-10")
        with self.assertRaisesRegex(ValueError, "non-positive Bounds dimensions"):
            check_master_collaboration(mroot, expected)

    def test_matrix_rejects_production_function_as_test_anchor(self):
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        nodes = {path.stem: check_xml(ET.parse(path).getroot(), path.stem)
                 for path in (ARCH / "as-is").glob("P*.bpmn")}
        # Case 1: duplicate source anchor placed into test column
        dup = text.replace(
            "[`malformed_body_is_not_logged_but_rejection_status_is_unchanged`](../../src/mcp/http_transport/tests/redaction.rs#L75)",
            "[`handle_mcp`](../../src/mcp/http_transport/mcp_handler.rs#L76)",
        )
        with self.assertRaisesRegex(ValueError, "must be distinct"):
            check_matrix(dup, nodes)
        # Case 2: distinct non-test production function placed into test column
        non_test = text.replace(
            "[`malformed_body_is_not_logged_but_rejection_status_is_unchanged`](../../src/mcp/http_transport/tests/redaction.rs#L75)",
            "[`authenticate_transport_principal`](../../src/mcp/http_transport/mod.rs#L60)",
        )
        with self.assertRaisesRegex(ValueError, "not a test declaration"):
            check_matrix(non_test, nodes)

    def test_new_process_grant_gates_prevent_bypass(self):
        # Bypass around gate from upstream node, or leak after denial _act task
        for proc_id, gate_id, origin_id, target_id in (
            ("P14", "P14_av_guard", "P14_av_start", "P14_av_proc"),
            ("P18", "P18_md_ws", "P18_md_ws_act", "P18_md_apply"),
            ("P19", "P19_grpc_auth", "P19_grpc_start", "P19_grpc_stream"),
            ("P22", "P22_gate_ok", "P22_gate_ok_act", "P22_required"),
        ):
            with self.subTest(proc_id=proc_id, gate_id=gate_id, origin=origin_id):
                root = ET.parse(ARCH / f"as-is/{proc_id}.bpmn").getroot()
                proc = root.find(B + "process")
                ET.SubElement(proc, B + "sequenceFlow",
                              {"id": f"{proc_id}_leak", "sourceRef": origin_id, "targetRef": target_id})
                ET.SubElement(proc.find(f"*[@id='{origin_id}']"), B + "outgoing").text = f"{proc_id}_leak"
                ET.SubElement(proc.find(f"*[@id='{target_id}']"), B + "incoming").text = f"{proc_id}_leak"
                with self.assertRaisesRegex(ValueError, f"{gate_id}: target exposed"):
                    check_xml(root, proc_id)

    def test_master_collaboration_rejects_broken_core_causality_swap(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        proc = root.find(f".//{B}process[@id='Proc_Core']")
        f18 = proc.find(f"{B}sequenceFlow[@id='MK_f18']")
        f7 = proc.find(f"{B}sequenceFlow[@id='MK_f7']")
        f18.set("targetRef", "MK_bg_end")
        f7.set("targetRef", "MK_result")
        for nid, old_f, new_f in (("MK_result", "MK_f18", "MK_f7"), ("MK_bg_end", "MK_f7", "MK_f18")):
            el = proc.find(f"*[@id='{nid}']")
            for inc in list(el.findall(B + "incoming")):
                if inc.text == old_f:
                    inc.text = new_f
        with self.assertRaisesRegex(ValueError, "MK_route must dominate"):
            check_master_collaboration(root, expected)

    def test_master_collaboration_rejects_denial_node_message_flow_and_end_target(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        mf = root.find(f".//{B}messageFlow[@id='MF_Edge_To_Core']")
        mf.set("sourceRef", "ME_deny")
        with self.assertRaisesRegex(ValueError, "denial node ME_deny cannot emit"):
            check_master_collaboration(root, expected)

        root2 = ET.parse(ARCH / MASTER_FILE).getroot()
        mf2 = root2.find(f".//{B}messageFlow[@id='MF_SDK_To_Edge']")
        mf2.set("targetRef", "ME_req_end")
        with self.assertRaisesRegex(ValueError, "invalid directional BPMN endpoint"):
            check_master_collaboration(root2, expected)

    def test_master_collaboration_rejects_guard_converted_to_task_or_renamed_allow(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        gw = root.find(".//*[@id='ME_allow']")
        gw.tag = B + "task"
        with self.assertRaisesRegex(ValueError, "must be a diverging exclusiveGateway"):
            check_master_collaboration(root, expected)

        root2 = ET.parse(ARCH / MASTER_FILE).getroot()
        f6 = root2.find(f".//{B}sequenceFlow[@id='ME_f6']")
        f6.set("name", "Negado")
        with self.assertRaisesRegex(ValueError, "positive branch must be labeled 'Sim'"):
            check_master_collaboration(root2, expected)

    def test_master_collaboration_rejects_dropped_message_or_reassigned_store_or_lane_swap(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        # 1. Dropping MF_Edge_To_Stream
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        co = root.find(B + "collaboration")
        co.remove(co.find(f"{B}messageFlow[@id='MF_Edge_To_Stream']"))
        plane = root.find(".//" + D + "BPMNPlane")
        plane.remove(plane.find(f"{D}BPMNEdge[@bpmnElement='MF_Edge_To_Stream']"))
        with self.assertRaisesRegex(ValueError, "unexpected cross-pool messageFlow inventory"):
            check_master_collaboration(root, expected)

        # 2. Moving SQLite association from ME_lock_open to ME_deny
        root2 = ET.parse(ARCH / MASTER_FILE).getroot()
        root2.find(f".//{B}association[@id='ME_A_SQLite']").set("sourceRef", "ME_deny")
        with self.assertRaisesRegex(ValueError, "unexpected data store associations"):
            check_master_collaboration(root2, expected)

        # 3. Swapping logical lanes of MK_search_ops and MK_graph_ops
        root3 = ET.parse(ARCH / MASTER_FILE).getroot()
        l_search = root3.find(f".//{B}lane[@id='Lane_Search']")
        l_graph = root3.find(f".//{B}lane[@id='Lane_Graph']")
        for ref in l_search.findall(B + "flowNodeRef"):
            if ref.text == "MK_search_ops":
                ref.text = "MK_graph_ops"
        for ref in l_graph.findall(B + "flowNodeRef"):
            if ref.text == "MK_graph_ops":
                ref.text = "MK_search_ops"
        with self.assertRaisesRegex(ValueError, "outside lane"):
            check_master_collaboration(root3, expected)

        # 4. Detaching ME_dispatch shape far outside bounds
        root4 = ET.parse(ARCH / MASTER_FILE).getroot()
        sh = root4.find(f".//{D}BPMNShape[@bpmnElement='ME_dispatch']")
        sh.find("{http://www.omg.org/spec/DD/20100524/DC}Bounds").set("x", "99999")
        with self.assertRaisesRegex(ValueError, "detached from|outside lane"):
            check_master_collaboration(root4, expected)

    def test_matrix_rejects_ts_call_expression_and_rust_non_contiguous_test_attr(self):
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        nodes = {path.stem: check_xml(ET.parse(path).getroot(), path.stem)
                 for path in (ARCH / "as-is").glob("P*.bpmn")}
        # 1. TS bare call expression `clearTimeout(timer);` at client.ts:312
        bad_ts = text.replace(
            "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
            "[`clearTimeout`](../../sdks/typescript/src/client.ts#L312)",
        )
        with self.assertRaisesRegex(ValueError, "stale link \\(source\\).*client.ts"):
            check_matrix(bad_ts, nodes)

        # 2. Rust production function right after closed mod tests (runtime.rs:113)
        bad_rs = text.replace(
            "[`macos_pdf_worker_fails_closed_without_hard_memory_limit`](../../src/intelligence/pdf_worker/runtime.rs#L106)",
            "[`apply_resource_limits`](../../src/intelligence/pdf_worker/runtime.rs#L113)",
        )
        with self.assertRaisesRegex(ValueError, "not a test declaration.*runtime.rs:113"):
            check_matrix(bad_rs, nodes)

        # 3. TS control-flow keyword `if (err instanceof EngramError) {` at client.ts:171
        bad_ts_if = text.replace(
            "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
            "[`if`](../../sdks/typescript/src/client.ts#L171)",
        )
        with self.assertRaisesRegex(ValueError, "stale link \\(source\\).*client.ts:171"):
            check_matrix(bad_ts_if, nodes)

        # 4. Rust fn embedded inside a Python multiline string fixture (test_generate_mcp_reference.py:135)
        bad_py_str = text.replace(
            "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
            "[`required_features`](../../scripts/test_generate_mcp_reference.py#L135)",
        )
        with self.assertRaisesRegex(ValueError, "stale link \\(source\\).*test_generate_mcp_reference.py:135"):
            check_matrix(bad_py_str, nodes)

    def test_master_collaboration_rejects_core_shortcut_realtime_leak_and_swapped_datastore_ref(self):
        expected = {f"P{i:02}" for i in range(1, AS_IS_PROCESS_COUNT + 1)}
        # 1. Shortcut MK_route -> MK_result bypassing MK_domain_pick/join
        root = ET.parse(ARCH / MASTER_FILE).getroot()
        core = root.find(f".//{B}process[@id='Proc_Core']")
        ET.SubElement(core, B + "sequenceFlow",
                      {"id": "MK_shortcut", "sourceRef": "MK_route", "targetRef": "MK_result"})
        ET.SubElement(core.find(f"{B}task[@id='MK_route']"), B + "outgoing").text = "MK_shortcut"
        ET.SubElement(core.find(f"{B}task[@id='MK_result']"), B + "incoming").text = "MK_shortcut"
        with self.assertRaisesRegex(ValueError, "MK_domain_pick must dominate"):
            check_master_collaboration(root, expected)

        # 2 & 3. Edge from ME_deny or ME_ingress into realtime ME_sub_serve
        for origin in ("ME_deny", "ME_ingress"):
            with self.subTest(leak_origin=origin):
                root2 = ET.parse(ARCH / MASTER_FILE).getroot()
                edge = root2.find(f".//{B}process[@id='Proc_Edge']")
                ET.SubElement(edge, B + "sequenceFlow",
                              {"id": "ME_rt_leak", "sourceRef": origin, "targetRef": "ME_sub_serve"})
                ET.SubElement(edge.find(f"{B}task[@id='{origin}']"), B + "outgoing").text = "ME_rt_leak"
                ET.SubElement(edge.find(f"{B}task[@id='ME_sub_serve']"), B + "incoming").text = "ME_rt_leak"
                with self.assertRaisesRegex(ValueError, "realtime subscribe component must stay completely isolated"):
                    check_master_collaboration(root2, expected)

        # 4. Swapping dataStoreRef between ME_DS_SQLite and MK_DS_HNSW
        root3 = ET.parse(ARCH / MASTER_FILE).getroot()
        root3.find(f".//{B}dataStoreReference[@id='ME_DS_SQLite']").set("dataStoreRef", "DS_HNSW")
        root3.find(f".//{B}dataStoreReference[@id='MK_DS_HNSW']").set("dataStoreRef", "DS_SQLite")
        with self.assertRaisesRegex(ValueError, "unexpected dataStoreRef mapping"):
            check_master_collaboration(root3, expected)

        # 5. Sync Core leaking into background embedding worker (MK_route -> MK_embed_bg)
        root4 = ET.parse(ARCH / MASTER_FILE).getroot()
        core4 = root4.find(f".//{B}process[@id='Proc_Core']")
        ET.SubElement(core4, B + "sequenceFlow",
                      {"id": "MK_bg_leak", "sourceRef": "MK_route", "targetRef": "MK_embed_bg"})
        ET.SubElement(core4.find(f"{B}task[@id='MK_route']"), B + "outgoing").text = "MK_bg_leak"
        ET.SubElement(core4.find(f"{B}task[@id='MK_embed_bg']"), B + "incoming").text = "MK_bg_leak"
        with self.assertRaisesRegex(ValueError, "background embedding worker must stay completely isolated"):
            check_master_collaboration(root4, expected)

        # 6. Cross-domain chaining (MK_mem_ops -> MK_search_ops)
        root5 = ET.parse(ARCH / MASTER_FILE).getroot()
        core5 = root5.find(f".//{B}process[@id='Proc_Core']")
        ET.SubElement(core5, B + "sequenceFlow",
                      {"id": "MK_chain", "sourceRef": "MK_mem_ops", "targetRef": "MK_search_ops"})
        ET.SubElement(core5.find(f"{B}task[@id='MK_mem_ops']"), B + "outgoing").text = "MK_chain"
        ET.SubElement(core5.find(f"{B}task[@id='MK_search_ops']"), B + "incoming").text = "MK_chain"
        with self.assertRaisesRegex(ValueError, "domain task .* must only connect MK_domain_pick -> MK_domain_join"):
            check_master_collaboration(root5, expected)

        # 7. Edge MCP bypass around ME_allow directly to ME_respond
        root6 = ET.parse(ARCH / MASTER_FILE).getroot()
        edge6 = root6.find(f".//{B}process[@id='Proc_Edge']")
        ET.SubElement(edge6, B + "sequenceFlow",
                      {"id": "ME_bypass_resp", "sourceRef": "ME_ingress", "targetRef": "ME_respond"})
        ET.SubElement(edge6.find(f"{B}task[@id='ME_ingress']"), B + "outgoing").text = "ME_bypass_resp"
        ET.SubElement(edge6.find(f"{B}task[@id='ME_respond']"), B + "incoming").text = "ME_bypass_resp"
        with self.assertRaisesRegex(ValueError, "ME_authz must dominate|ME_allow must dominate"):
            check_master_collaboration(root6, expected)

        # 8. Edge MCP bypass around ME_authz (ME_ingress -> ME_allow)
        root7 = ET.parse(ARCH / MASTER_FILE).getroot()
        edge7 = root7.find(f".//{B}process[@id='Proc_Edge']")
        ET.SubElement(edge7, B + "sequenceFlow",
                      {"id": "ME_skip_authz", "sourceRef": "ME_ingress", "targetRef": "ME_allow"})
        ET.SubElement(edge7.find(f"{B}task[@id='ME_ingress']"), B + "outgoing").text = "ME_skip_authz"
        ET.SubElement(edge7.find(f"{B}exclusiveGateway[@id='ME_allow']"), B + "incoming").text = "ME_skip_authz"
        with self.assertRaisesRegex(ValueError, "ME_authz must dominate"):
            check_master_collaboration(root7, expected)

        # 9. Swapping participant processRef between Part_Core and Part_Edge
        root8 = ET.parse(ARCH / MASTER_FILE).getroot()
        root8.find(f".//{B}participant[@id='Part_Core']").set("processRef", "Proc_Edge")
        root8.find(f".//{B}participant[@id='Part_Edge']").set("processRef", "Proc_Core")
        with self.assertRaisesRegex(ValueError, "unexpected participant/process mapping"):
            check_master_collaboration(root8, expected)

        # 10. Boot shortcut ME_boot_start -> ME_serve_rt skipping ME_lock_open
        root9 = ET.parse(ARCH / MASTER_FILE).getroot()
        edge9 = root9.find(f".//{B}process[@id='Proc_Edge']")
        ET.SubElement(edge9, B + "sequenceFlow",
                      {"id": "ME_skip_lock", "sourceRef": "ME_boot_start", "targetRef": "ME_serve_rt"})
        ET.SubElement(edge9.find(f"{B}startEvent[@id='ME_boot_start']"), B + "outgoing").text = "ME_skip_lock"
        ET.SubElement(edge9.find(f"{B}task[@id='ME_serve_rt']"), B + "incoming").text = "ME_skip_lock"
        with self.assertRaisesRegex(ValueError, "unexpected sequenceFlow inventory"):
            check_master_collaboration(root9, expected)

        # 11. Converting ME_join into a task
        root10 = ET.parse(ARCH / MASTER_FILE).getroot()
        me_join = root10.find(".//*[@id='ME_join']")
        me_join.tag = B + "task"
        me_join.attrib.pop("gatewayDirection", None)
        with self.assertRaisesRegex(ValueError, "unexpected exclusiveGateway inventory"):
            check_master_collaboration(root10, expected)

        # 12. Adding 3rd outgoing edge on ME_allow pointing to ME_deny labeled 'Sim'
        root11 = ET.parse(ARCH / MASTER_FILE).getroot()
        edge11 = root11.find(f".//{B}process[@id='Proc_Edge']")
        edge11.find(f"{B}sequenceFlow[@id='ME_f6']").set("name", "Sem permissão")
        ET.SubElement(edge11, B + "sequenceFlow",
                      {"id": "ME_f_extra", "sourceRef": "ME_allow", "targetRef": "ME_deny", "name": "Sim"})
        ET.SubElement(edge11.find(f"{B}exclusiveGateway[@id='ME_allow']"), B + "outgoing").text = "ME_f_extra"
        ET.SubElement(edge11.find(f"{B}task[@id='ME_deny']"), B + "incoming").text = "ME_f_extra"
        with self.assertRaisesRegex(ValueError, "denial guard must be binary"):
            check_master_collaboration(root11, expected)

        # 13. Duplicate MK_mem_ops -> MK_domain_join edge
        root12 = ET.parse(ARCH / MASTER_FILE).getroot()
        core12 = root12.find(f".//{B}process[@id='Proc_Core']")
        ET.SubElement(core12, B + "sequenceFlow",
                      {"id": "MK_dup_out", "sourceRef": "MK_mem_ops", "targetRef": "MK_domain_join"})
        ET.SubElement(core12.find(f"{B}task[@id='MK_mem_ops']"), B + "outgoing").text = "MK_dup_out"
        ET.SubElement(core12.find(f"{B}exclusiveGateway[@id='MK_domain_join']"), B + "incoming").text = "MK_dup_out"
        with self.assertRaisesRegex(ValueError, "domain task MK_mem_ops must only connect"):
            check_master_collaboration(root12, expected)

        # 14. Cycle MK_result -> MK_domain_pick
        root13 = ET.parse(ARCH / MASTER_FILE).getroot()
        core13 = root13.find(f".//{B}process[@id='Proc_Core']")
        ET.SubElement(core13, B + "sequenceFlow",
                      {"id": "MK_cycle", "sourceRef": "MK_result", "targetRef": "MK_domain_pick"})
        ET.SubElement(core13.find(f"{B}task[@id='MK_result']"), B + "outgoing").text = "MK_cycle"
        ET.SubElement(core13.find(f"{B}exclusiveGateway[@id='MK_domain_pick']"), B + "incoming").text = "MK_cycle"
        with self.assertRaisesRegex(ValueError, "unexpected sequenceFlow inventory"):
            check_master_collaboration(root13, expected)

        # 15 & 16. Unsupported parallelGateway / inclusiveGateway injected into Proc_Core (F5-02)
        for bad_gw in ("parallelGateway", "inclusiveGateway"):
            with self.subTest(unsupported_gateway=bad_gw):
                root14 = ET.parse(ARCH / MASTER_FILE).getroot()
                core14 = root14.find(f".//{B}process[@id='Proc_Core']")
                ET.SubElement(core14, B + bad_gw, {"id": "MK_orphan"})
                with self.assertRaisesRegex(ValueError, "unsupported BPMN process element"):
                    check_master_collaboration(root14, expected)

    def test_p16_rejects_bypassing_idempotency_gate_and_inverted_branch_labels(self):
        root = ET.parse(ARCH / "as-is/P16.bpmn").getroot()
        proc = root.find(B + "process")
        ET.SubElement(proc, B + "sequenceFlow",
                      {"id": "P16_skip_idem", "sourceRef": "P16_confirm_gate", "targetRef": "P16_apply_gate", "name": "Direto"})
        ET.SubElement(proc.find(f"{B}exclusiveGateway[@id='P16_confirm_gate']"), B + "outgoing").text = "P16_skip_idem"
        ET.SubElement(proc.find(f"{B}exclusiveGateway[@id='P16_apply_gate']"), B + "incoming").text = "P16_skip_idem"
        with self.assertRaisesRegex(ValueError, "denial guard must be binary|bypasses required gate"):
            check_xml(root, "P16")

        # Also redirect the positive flow from P16_confirm_gate directly to P16_apply_gate
        root2 = ET.parse(ARCH / "as-is/P16.bpmn").getroot()
        proc2 = root2.find(B + "process")
        for sf in proc2.findall(B + "sequenceFlow"):
            if sf.get("sourceRef") == "P16_confirm_gate" and sf.get("targetRef") == "P16_idem":
                sf.set("targetRef", "P16_apply_gate")
                fid = sf.attrib["id"]
                idem = proc2.find(f"{B}exclusiveGateway[@id='P16_idem']")
                for inc in list(idem.findall(B + "incoming")):
                    if inc.text == fid:
                        idem.remove(inc)
                ET.SubElement(proc2.find(f"{B}exclusiveGateway[@id='P16_apply_gate']"), B + "incoming").text = fid
                break
        with self.assertRaisesRegex(ValueError, "disconnected node|bypasses required gate"):
            check_xml(root2, "P16")

        # F5-04: flipping Sim/Não labels on P16_idem or P16_dryrun_gate must fail
        for f_yes, f_no in (("P16_f31", "P16_f32"), ("P16_f36", "P16_f37")):
            with self.subTest(flipped=(f_yes, f_no)):
                root3 = ET.parse(ARCH / "as-is/P16.bpmn").getroot()
                proc3 = root3.find(B + "process")
                sf_a = proc3.find(f"{B}sequenceFlow[@id='{f_yes}']")
                sf_b = proc3.find(f"{B}sequenceFlow[@id='{f_no}']")
                a_name, b_name = sf_a.get("name"), sf_b.get("name")
                sf_a.set("name", b_name)
                sf_b.set("name", a_name)
                with self.assertRaisesRegex(ValueError, "unexpected gateway branch mapping"):
                    check_xml(root3, "P16")

    def test_lexical_maskers_and_matrix_reject_strings_comments_and_heredocs(self):
        rust_src = (
            'let fixture = r#"\n'
            'pub fn fake_in_raw() {}\n'
            '"#;\n'
            '/*\n'
            'pub fn fake_in_block() {}\n'
            '*/\n'
            'pub async fn real_fn<T>(x: T) {}\n'
        )
        rust_masked = _mask_rust_code_lines(rust_src)
        self.assertIsNone(RUST_FN_DECL.match(rust_masked[1]))
        self.assertIsNone(RUST_FN_DECL.match(rust_masked[4]))
        self.assertEqual(RUST_FN_DECL.match(rust_masked[6]).group(1), "real_fn")

        ts_src = (
            'const tpl = `\n'
            'export async function fakeInTemplate() {\n'
            '`;\n'
            '/*\n'
            'it("fake in comment", () => {});\n'
            '*/\n'
            'async realMethod<T>(x: T): Promise<T> {\n'
        )
        ts_masked, ts_noncode = _mask_ts_code_lines(ts_src)
        self.assertTrue(ts_noncode[1])
        self.assertTrue(ts_noncode[4])
        self.assertFalse(ts_noncode[6])
        self.assertIn("realMethod", ts_masked[6])

        # End-to-end check_matrix adversarial fixtures (F4-06: Rust doc attr, TS nested template/line-cont, Shell heredocs/quotes)
        text = (ARCH / "rastreabilidade.md").read_text(encoding="utf-8")
        nodes = {path.stem: check_xml(ET.parse(path).getroot(), path.stem)
                 for path in (ARCH / "as-is").glob("P*.bpmn")}
        real_read_text = Path.read_text

        fake_files = {
            "scripts/_fake_rs_doc.rs": '#[doc = "Example #[test]"]\nfn fake() {}\n',
            "scripts/_fake_rs_stringify.rs": '#[doc = stringify!(#[test])]\nfn test_mcp_dream_candidate_review_and_apply() {}\n',
            "scripts/_fake_ts_nested.ts": 'const t = `${ok ? `\nexport function fake() {}\n` : ""}`;\n',
            "scripts/_fake_ts_quote.ts": "const s = '\\\nit(\"fake\", () => {});';\n",
            "scripts/_fake_ts_regex.ts": 'const re = /`/;\nconst t = `\nit("throws EngramError on a tool error envelope (isError: true)", () => {});\n`;\n',
            "scripts/_fake_ts_regex_src.ts": 'const re = /`/;\nconst t = `\nexport function mcpCall() {}\n`;\n',
            "scripts/_fake_sh_escaped.sh": "cat <<\\EOF\nfake() { :; }\nEOF\n",
            "scripts/_fake_sh_hyphen.sh": "cat <<'END-TEXT'\nfake() { :; }\nEND-TEXT\n",
            "scripts/_fake_sh_multi.sh": "cat <<A <<B\nA\nfake() { :; }\nB\n",
            "scripts/_fake_sh_quote.sh": "s='\nfake() { :; }\n'\n",
            "scripts/_fake_sh_empty.sh": "cat <<''\nverify_manifest() { :; }\n\n",
            "scripts/_fake_sh_hash.sh": "cat <<END#TEXT\nverify_manifest() { :; }\nEND#TEXT\n",
        }
        resolved_fakes = {str((ARCH.parent.parent / rel).resolve()): body for rel, body in fake_files.items()}

        def fake_read_text(self_path, *args, **kwargs):
            key = str(self_path.resolve())
            if key in resolved_fakes:
                return resolved_fakes[key]
            return real_read_text(self_path, *args, **kwargs)

        cases = [
            ("rs_doc", "[`test_local_storage`](../../src/storage/image_storage.rs#L833)",
             "[`fake`](../../scripts/_fake_rs_doc.rs#L2)", "not a test declaration"),
            ("rs_stringify", "[`test_mcp_dream_candidate_review_and_apply`](../../tests/dream_integration.rs#L516)",
             "[`test_mcp_dream_candidate_review_and_apply`](../../scripts/_fake_rs_stringify.rs#L2)", "not a test declaration"),
            ("ts_nested", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`fake`](../../scripts/_fake_ts_nested.ts#L2)", "stale link \\(source\\)"),
            ("ts_quote", "[`throws EngramError on a tool error envelope (isError: true)`](../../sdks/typescript/src/contract.test.ts#L209)",
             "[`fake`](../../scripts/_fake_ts_quote.ts#L2)", "stale link \\(test\\)"),
            ("ts_regex_test", "[`throws EngramError on a tool error envelope (isError: true)`](../../sdks/typescript/src/contract.test.ts#L209)",
             "[`throws EngramError on a tool error envelope (isError: true)`](../../scripts/_fake_ts_regex.ts#L3)", "stale link \\(test\\)"),
            ("ts_regex_src", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`mcpCall`](../../scripts/_fake_ts_regex_src.ts#L3)", "stale link \\(source\\)"),
            ("sh_escaped", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`fake`](../../scripts/_fake_sh_escaped.sh#L2)", "stale link \\(source\\)"),
            ("sh_hyphen", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`fake`](../../scripts/_fake_sh_hyphen.sh#L2)", "stale link \\(source\\)"),
            ("sh_multi", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`fake`](../../scripts/_fake_sh_multi.sh#L3)", "stale link \\(source\\)"),
            ("sh_quote", "[`mcpCall`](../../sdks/typescript/src/client.ts#L316)",
             "[`fake`](../../scripts/_fake_sh_quote.sh#L2)", "stale link \\(source\\)"),
            ("sh_empty_delim", "[`verify_manifest`](../../scripts/sign-candidate-manifest.sh#L71)",
             "[`verify_manifest`](../../scripts/_fake_sh_empty.sh#L2)", "stale link \\(source\\)"),
            ("sh_hash_delim", "[`verify_manifest`](../../scripts/sign-candidate-manifest.sh#L71)",
             "[`verify_manifest`](../../scripts/_fake_sh_hash.sh#L2)", "stale link \\(source\\)"),
        ]
        with mock.patch.object(Path, "read_text", fake_read_text):
            for cache in (_rust_masked_lines, _rust_fn_defs, _ts_masked_file, _sh_fn_defs):
                cache.cache_clear()
            for name, target_anchor, replacement_anchor, expected_err in cases:
                with self.subTest(case=name):
                    mutated = text.replace(target_anchor, replacement_anchor)
                    self.assertNotEqual(mutated, text)
                    with self.assertRaisesRegex(ValueError, expected_err):
                        check_matrix(mutated, nodes)
        self.assertEqual(_scan_sh_fn_defs("verify_manifest() {\n  :\n}\n"), {(1, "verify_manifest"): True})


if __name__ == "__main__":
    unittest.main()
