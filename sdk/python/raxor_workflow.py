"""RAXOR workflow builder stub (Python) — Wave 1, docs/RSI-PLAN.md §2.6.

Emits the language-agnostic workflow IR JSON
(``raxor.workflow-ir.v1``, schema ``schemas/raxor-workflow-ir.v1.schema.json``)
without using the DSL. The DSL is one optional authoring surface; this
builder is another producer of the same data (CORBA lesson: IR is the
contract). Output still goes through server-side template validation,
static analysis, handler pinning, and publish gates — no privileged path.

Stdlib only. Example:

    from raxor_workflow import Workflow, exists, eq

    wf = (Workflow("commentary_episode")
          .param("topic", "string", required=True)
          .param("publish", "boolean", default=False)
          .step("preflight", "ai.raxor.nip.preflight",
                effects=["local_idempotent"])
          .agent_task("review", instruction="Verify claims",
                      ensures=eq("output.tier", "tier2_llm"),
                      effects=["external_non_idempotent"]))
    ir = wf.to_ir()          # dict, raxor.workflow-ir.v1
    print(wf.to_json())

Sequential ``step`` calls chain places start -> after_<step> -> ... -> done,
matching the DSL compiler's ``seq`` lowering. For explicit nets use
``place``/``transition``/``arc`` instead (do not mix the two styles).
"""

import json

IR_SCHEMA_VERSION = "raxor.workflow-ir.v1"
TEMPLATE_SCHEMA_VERSION = "raxor.workflow-template.v1"
EFFECT_ATOMS = {
    "pure", "local_idempotent", "external_non_idempotent",
    "fs.read", "fs.write", "network", "gpu", "approval",
}
PARAM_TYPES = {"string", "number", "integer", "boolean", "object", "array", "secret_ref"}


def _pointer(path):
    """'output.tier' -> '/output/tier'; '/output/tier' passes through."""
    return path if path.startswith("/") else "/" + path.replace(".", "/")


# --- contract expression helpers (same AST shape as the Rust Guard) ---

def exists(path):
    return {"op": "exists", "path": _pointer(path)}


def eq(path, value):
    return {"op": "eq", "path": _pointer(path), "value": value}


def neq(path, value):
    return {"op": "neq", "path": _pointer(path), "value": value}


def in_(path, values):
    return {"op": "in", "path": _pointer(path), "values": list(values)}


def gt(path, value):
    return {"op": "gt", "path": _pointer(path), "value": value}


def lt(path, value):
    return {"op": "lt", "path": _pointer(path), "value": value}


def all_of(*args):
    return {"op": "all_of", "args": list(args)}


def any_of(*args):
    return {"op": "any_of", "args": list(args)}


def not_(arg):
    return {"op": "not", "arg": arg}


def param_ref(name):
    """DSL-equivalent params.x placeholder: {"$param": name} (Wave 3)."""
    return {"$param": name}


class Workflow:
    def __init__(self, name):
        if not name:
            raise ValueError("workflow name must be non-empty")
        self.name = name
        self._params = []
        self._places = []        # explicit-net places, in declaration order
        self._transitions = []
        self._arcs = []
        self._contracts = []
        self._bounds = {"max_tokens": 1024, "max_dynamic_nodes": 0, "max_depth": 0}
        self._seq_steps = []     # sequential builder steps
        self._explicit = False

    # --- declaration ---

    def param(self, name, type="string", required=False, default=None, description=None):
        if type not in PARAM_TYPES:
            raise ValueError(f"unknown param type {type!r} (one of {sorted(PARAM_TYPES)})")
        if any(p["name"] == name for p in self._params):
            raise ValueError(f"duplicate param {name!r}")
        p = {"name": name, "type": type, "required": bool(required)}
        if default is not None:
            p["default"] = default
        if description is not None:
            p["description"] = description
        self._params.append(p)
        return self

    def bounds(self, max_tokens=1024, max_dynamic_nodes=0, max_depth=0):
        self._bounds = {
            "max_tokens": max_tokens,
            "max_dynamic_nodes": max_dynamic_nodes,
            "max_depth": max_depth,
        }
        return self

    # --- sequential builder ---

    def step(self, key, handler, args=None, *, label=None, requires=None,
             ensures=None, effects=None, guard=None, retry=None,
             timeout_ms=None, on_error=None):
        self._check_not_explicit("step")
        self._seq_steps.append(self._transition(
            key, handler, args, label=label, requires=requires, ensures=ensures,
            effects=effects, guard=guard, retry=retry, timeout_ms=timeout_ms,
            on_error=on_error))
        return self

    def agent_task(self, key, *, profile_id="default", instruction="", **kw):
        args = {"profile_id": profile_id, "instruction": instruction}
        args.update(kw.pop("args", {}) or {})
        return self.step(key, "raxor.agent_task", args, **kw)

    def subworkflow(self, key, workflow, args=None, **kw):
        """Reserved leaf: compiles to raxor.subworkflow (not yet executable,
        Wave 4 — docs/RSI-PLAN.md §2.3)."""
        merged = dict(args or {})
        merged["workflow"] = workflow
        return self.step(key, "raxor.subworkflow", merged, **kw)

    # --- explicit net builder ---

    def place(self, key, *, start=False, end=False, color=None, label=None):
        self._check_not_sequential("place")
        p = {"key": key, "is_start": bool(start), "is_end": bool(end)}
        if color is not None:
            p["color_set"] = color
        if label is not None:
            p["label"] = label
        self._places.append(p)
        return self

    def transition(self, key, handler, args=None, **kw):
        self._check_not_sequential("transition")
        self._transitions.append(self._transition(key, handler, args, **kw))
        return self

    def arc(self, from_, to, *, read=False):
        self._check_not_sequential("arc")
        self._arcs.append({"from": from_, "to": to, "read": bool(read)})
        return self

    # --- emit ---

    def to_ir(self):
        if self._seq_steps:
            places, transitions, arcs = self._lower_seq()
        elif self._explicit:
            places, transitions, arcs = self._places, self._transitions, self._arcs
        else:
            raise ValueError("workflow has no steps (step/agent_task or place/transition/arc)")
        ir = {
            "schema_version": IR_SCHEMA_VERSION,
            "name": self.name,
            "definition": {
                "schema_version": TEMPLATE_SCHEMA_VERSION,
                "params": self._params,
                "places": places,
                "transitions": transitions,
                "arcs": arcs,
                "bounds": self._bounds,
            },
        }
        if self._contracts:
            ir["contracts"] = self._contracts
        return ir

    def to_json(self, **kw):
        return json.dumps(self.to_ir(), **kw)

    # --- internals ---

    def _check_not_explicit(self, what):
        if self._explicit:
            raise ValueError(f"cannot mix sequential {what}() with explicit net builder")

    def _check_not_sequential(self, what):
        if self._seq_steps:
            raise ValueError(f"cannot mix explicit {what}() with sequential step() builder")
        self._explicit = True

    def _transition(self, key, handler, args, *, label=None, requires=None,
                    ensures=None, effects=None, guard=None, retry=None,
                    timeout_ms=None, on_error=None, schema_version=1):
        effects = list(effects or [])
        unknown = [e for e in effects if e not in EFFECT_ATOMS]
        if unknown:
            raise ValueError(f"unknown effect atom(s) {unknown} (one of {sorted(EFFECT_ATOMS)})")
        t = {
            "key": key,
            "handler_key": handler,
            "handler_schema_version": schema_version,
            "args": args or {},
            "guard": guard or {"op": "always"},
            "join": {"kind": "all", "on_failure": "fail"},
            "retry": retry or {"max_attempts": 1, "backoff_ms": 0},
        }
        if label is not None:
            t["label"] = label
        if timeout_ms is not None:
            t["timeout_ms"] = timeout_ms
        if on_error is not None:
            t["error_place"] = on_error
        if requires is not None or ensures is not None or effects:
            c = {"transition": key}
            if requires is not None:
                c["requires"] = requires
                # requires projects to the runtime guard when guard-expressible
                # (params/tokens roots), mirroring the DSL compiler.
                if t["guard"] == {"op": "always"} and _guard_expressible(requires):
                    t["guard"] = requires
            if ensures is not None:
                c["ensures"] = ensures
            if effects:
                c["effects"] = effects
            self._contracts.append(c)
        return t

    def _lower_seq(self):
        places = [{"key": "start", "is_start": True, "is_end": False},
                  {"key": "done", "is_start": False, "is_end": True}]
        transitions, arcs = [], []
        cur = "start"
        for i, t in enumerate(self._seq_steps):
            last = i + 1 == len(self._seq_steps)
            out = "done" if last else f"after_{t['key']}"
            if not last:
                places.append({"key": out, "is_start": False, "is_end": False})
            arcs.append({"from": cur, "to": t["key"], "read": False})
            arcs.append({"from": t["key"], "to": out, "read": False})
            transitions.append(t)
            cur = out
        return places, transitions, arcs


def _guard_expressible(expr):
    op = expr.get("op")
    if op in ("all_of", "any_of"):
        return all(_guard_expressible(a) for a in expr.get("args", []))
    if op == "not":
        return _guard_expressible(expr.get("arg", {}))
    if op == "always":
        return True
    path = expr.get("path", "")
    return path == "/params" or path.startswith("/params/") or path.startswith("/tokens/")
