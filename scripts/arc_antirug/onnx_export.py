import json
from typing import Any, Dict, List, Sequence, Tuple

import numpy as np
import onnx
from onnx import TensorProto, helper

from arc_antirug.calibrate import Calibrator, IsotonicSteps, floor_float32
from arc_antirug.schema import FEATURES

Nodes = Dict[str, List[Any]]


def empty_nodes() -> Nodes:
    return {name: [] for name in (
        "nodes_treeids", "nodes_nodeids", "nodes_featureids", "nodes_values", "nodes_modes", "nodes_truenodeids",
        "nodes_falsenodeids", "nodes_missing_value_tracks_true", "target_treeids", "target_nodeids", "target_ids",
        "target_weights")}


def add_node(nodes: Nodes, tree: int, node: int, feature: int, value: float, mode: str, yes: int, no: int,
             missing: int) -> None:
    for name, item in zip(tuple(nodes)[:8], (tree, node, feature, value, mode, yes, no, missing)):
        nodes[name].append(item)


def add_leaf(nodes: Nodes, tree: int, node: int, weight: float) -> None:
    add_node(nodes, tree, node, 0, 0.0, "LEAF", 0, 0, 0)
    for name, item in zip(tuple(nodes)[8:], (tree, node, 0, weight)):
        nodes[name].append(item)


def missing_goes_left(node: Dict[str, Any]) -> bool:
    if node["missing_type"] == "NaN":
        return bool(node["default_left"])
    return bool(0.0 <= node["threshold"])


def add_lightgbm_tree(nodes: Nodes, tree: int, root: Dict[str, Any]) -> None:
    pending: List[Tuple[Dict[str, Any], int]] = [(root, 0)]
    following = 1
    while pending:
        current, identity = pending.pop()
        if "split_feature" not in current:
            add_leaf(nodes, tree, identity, float(current["leaf_value"]))
            continue
        if current["decision_type"] != "<=":
            raise ValueError("only numerical splits can be exported")
        yes, no = following, following + 1
        following += 2
        add_node(nodes, tree, identity, int(current["split_feature"]), floor_float32(float(current["threshold"])),
                 "BRANCH_LEQ", yes, no, int(missing_goes_left(current)))
        pending.append((current["left_child"], yes))
        pending.append((current["right_child"], no))


def step_tree(steps: IsotonicSteps) -> Nodes:
    nodes = empty_nodes()
    pending: List[Tuple[int, int, int]] = [(0, len(steps.values), 0)]
    following = 1
    while pending:
        low, high, identity = pending.pop()
        if high - low == 1:
            add_leaf(nodes, 0, identity, float(steps.values[low]))
            continue
        middle = (low + high) // 2
        yes, no = following, following + 1
        following += 2
        add_node(nodes, 0, identity, 0, float(steps.edges[middle - 1]), "BRANCH_LEQ", yes, no, 0)
        pending.append((low, middle, yes))
        pending.append((middle, high, no))
    return nodes


def regressor(nodes: Nodes, source: str, target: str) -> onnx.NodeProto:
    attributes: Dict[str, Any] = {**nodes, "n_targets": 1, "aggregate_function": "SUM", "post_transform": "NONE"}
    return helper.make_node("TreeEnsembleRegressor", [source], [target], name=target, domain="ai.onnx.ml", **attributes)


def head_nodes(name: str, dump: Dict[str, Any], calibrator: Calibrator) -> Tuple[List[onnx.NodeProto], List[Any]]:
    trees = empty_nodes()
    for index, tree in enumerate(dump["tree_info"]):
        add_lightgbm_tree(trees, index, tree["tree_structure"])
    margin = f"{name}_margin"
    parts = [regressor(trees, "features", margin)]
    if isinstance(calibrator, IsotonicSteps):
        return parts + [regressor(step_tree(calibrator), margin, f"{name}_probability")], []
    constants = [helper.make_tensor(f"{name}_slope", TensorProto.FLOAT, [1], [calibrator.slope]),
                 helper.make_tensor(f"{name}_intercept", TensorProto.FLOAT, [1], [calibrator.intercept])]
    parts += [helper.make_node("Mul", [margin, f"{name}_slope"], [f"{name}_scaled"]),
              helper.make_node("Add", [f"{name}_scaled", f"{name}_intercept"], [f"{name}_shifted"]),
              helper.make_node("Sigmoid", [f"{name}_shifted"], [f"{name}_probability"])]
    return parts, constants


def build_model(phase: str, heads: Sequence[Tuple[str, Dict[str, Any], Calibrator]],
                metadata: Dict[str, Any]) -> onnx.ModelProto:
    nodes: List[onnx.NodeProto] = []
    constants: List[Any] = []
    outputs: List[Any] = []
    for name, dump, calibrator in heads:
        parts, values = head_nodes(name, dump, calibrator)
        nodes += parts
        constants += values
        outputs += [helper.make_tensor_value_info(f"{name}_{kind}", TensorProto.FLOAT, [None, 1])
                    for kind in ("margin", "probability")]
    graph = helper.make_graph(
        nodes, f"arc_antirug_{phase}",
        [helper.make_tensor_value_info("features", TensorProto.FLOAT, [None, len(FEATURES)])], outputs, constants)
    model = helper.make_model(graph, producer_name="arc-antirug", producer_version="2",
                              opset_imports=[helper.make_opsetid("", 17), helper.make_opsetid("ai.onnx.ml", 3)])
    model.ir_version = 9
    entries = {"feature_names": json.dumps(FEATURES), **{k: json.dumps(v, sort_keys=True) for k, v in metadata.items()}}
    for key in sorted(entries):
        item = model.metadata_props.add()
        item.key, item.value = key, entries[key]
    onnx.checker.check_model(model)
    return model


def explanation_trees(dump: Dict[str, Any]) -> List[Dict[str, List[float]]]:
    trees: List[Dict[str, List[float]]] = []
    for info in dump["tree_info"]:
        tree: Dict[str, List[float]] = {name: [] for name in ("f", "t", "l", "r", "m", "v", "c")}
        pending: List[Tuple[Dict[str, Any], int]] = [(info["tree_structure"], -1)]
        while pending:
            current, parent = pending.pop(0)
            identity = len(tree["f"])
            if parent >= 0:
                tree["l" if tree["l"][parent] < 0 else "r"][parent] = identity
            leaf = "split_feature" not in current
            row = ((-1, 0.0, 0, 0, 0, float(np.float32(current["leaf_value"])), current.get("leaf_count", 0))
                   if leaf else (current["split_feature"], floor_float32(float(current["threshold"])), -1, -1,
                                 int(missing_goes_left(current)), 0.0, current["internal_count"]))
            for name, value in zip(tree, row):
                tree[name].append(value)
            if not leaf:
                pending += [(current["left_child"], identity), (current["right_child"], identity)]
        trees.append(tree)
    return trees
