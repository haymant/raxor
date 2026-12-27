"""Unittest for the Python workflow builder stub. Run:
    python3 -m unittest discover -s sdk/python -v
"""
import json
import unittest

from raxor_workflow import Workflow, eq, exists, param_ref


class BuilderTest(unittest.TestCase):
    def test_sequential_ir_shape(self):
        wf = (Workflow("commentary_episode")
              .param("topic", "string", required=True)
              .param("publish", "boolean", default=False)
              .step("preflight", "ai.raxor.nip.preflight",
                    effects=["local_idempotent"])
              .agent_task("review", instruction="Verify claims",
                          requires=exists("tokens.after_preflight.claims"),
                          ensures=eq("output.tier", "tier2_llm"),
                          effects=["external_non_idempotent"]))
        ir = wf.to_ir()
        self.assertEqual(ir["schema_version"], "raxor.workflow-ir.v1")
        self.assertEqual(ir["name"], "commentary_episode")
        d = ir["definition"]
        self.assertEqual(d["schema_version"], "raxor.workflow-template.v1")
        self.assertEqual([p["key"] for p in d["places"]],
                         ["start", "done", "after_preflight"])
        self.assertEqual([t["key"] for t in d["transitions"]],
                         ["preflight", "review"])
        self.assertEqual(d["transitions"][1]["handler_key"], "raxor.agent_task")
        # requires projected to guard; ensures stays in contract sidecar
        self.assertEqual(d["transitions"][1]["guard"],
                         {"op": "exists", "path": "/tokens/after_preflight/claims"})
        review = [c for c in ir["contracts"] if c["transition"] == "review"][0]
        self.assertEqual(review["ensures"],
                         {"op": "eq", "path": "/output/tier", "value": "tier2_llm"})
        json.dumps(ir)  # serialisable

    def test_explicit_net_and_param_ref(self):
        wf = (Workflow("w")
              .param("directory", "string", default=".")
              .place("start", start=True).place("done", end=True)
              .transition("find", "builtin.latest_file",
                          {"directory": param_ref("directory")})
              .arc("start", "find").arc("find", "done"))
        ir = wf.to_ir()
        self.assertEqual(ir["definition"]["transitions"][0]["args"],
                         {"directory": {"$param": "directory"}})
        self.assertNotIn("contracts", ir)

    def test_rejects_bad_input(self):
        with self.assertRaises(ValueError):
            Workflow("w").param("x", "bogus")
        with self.assertRaises(ValueError):
            Workflow("w").step("a", "builtin.map", effects=["magic"])
        with self.assertRaises(ValueError):
            Workflow("w").step("a", "builtin.map").place("p")
        with self.assertRaises(ValueError):
            Workflow("empty").to_ir()


if __name__ == "__main__":
    unittest.main()
