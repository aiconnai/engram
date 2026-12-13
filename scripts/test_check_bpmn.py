"""Exercise negative cases without mutating the reviewed diagrams."""

import unittest
import xml.etree.ElementTree as ET

if __package__:
    from .check_bpmn import ARCH, B, D, check_matrix, check_xml
else:
    from check_bpmn import ARCH, B, D, check_matrix, check_xml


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


if __name__ == "__main__":
    unittest.main()
