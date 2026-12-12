import type { Tree } from "./contract.mjs";

interface PathEntry {
  feature: number;
  zero: number;
  one: number;
  weight: number;
}

function at<T>(values: ArrayLike<T>, index: number): T {
  const value = values[index];
  if (value === undefined) throw new RangeError(`index ${index} is outside the tree`);
  return value;
}

export function goesLeft(tree: Tree, node: number, row: Float32Array): boolean {
  const value = at(row, at(tree.f, node));
  return Number.isNaN(value) ? at(tree.m, node) === 1 : value <= at(tree.t, node);
}

function extend(path: PathEntry[], zero: number, one: number, feature: number): PathEntry[] {
  const next = path.map((entry) => ({ ...entry }));
  const depth = next.length;
  next.push({ feature, zero, one, weight: depth === 0 ? 1 : 0 });
  for (let i = depth - 1; i >= 0; i -= 1) {
    const current = at(next, i);
    const above = at(next, i + 1);
    above.weight += (one * current.weight * (i + 1)) / (depth + 1);
    current.weight = (zero * current.weight * (depth - i)) / (depth + 1);
  }
  return next;
}

function unwind(path: PathEntry[], index: number): PathEntry[] {
  const depth = path.length - 1;
  const next = path.map((entry) => ({ ...entry }));
  const { zero, one } = at(next, index);
  let portion = at(next, depth).weight;
  for (let i = depth - 1; i >= 0; i -= 1) {
    const current = at(next, i);
    if (one !== 0) {
      const held = current.weight;
      current.weight = (portion * (depth + 1)) / ((i + 1) * one);
      portion = held - (current.weight * zero * (depth - i)) / (depth + 1);
    } else {
      current.weight = (current.weight * (depth + 1)) / (zero * (depth - i));
    }
  }
  for (let i = index; i < depth; i += 1) {
    const { feature, zero: shiftedZero, one: shiftedOne } = at(next, i + 1);
    Object.assign(at(next, i), { feature, zero: shiftedZero, one: shiftedOne });
  }
  next.pop();
  return next;
}

function unwoundSum(path: readonly PathEntry[], index: number): number {
  const depth = path.length - 1;
  const { zero, one } = at(path, index);
  let portion = at(path, depth).weight;
  let total = 0;
  for (let i = depth - 1; i >= 0; i -= 1) {
    const weight = at(path, i).weight;
    if (one !== 0) {
      const restored = (portion * (depth + 1)) / ((i + 1) * one);
      total += restored;
      portion = weight - (restored * zero * (depth - i)) / (depth + 1);
    } else {
      total += (weight * (depth + 1)) / (zero * (depth - i));
    }
  }
  return total;
}

function descend(
  tree: Tree,
  row: Float32Array,
  output: Float64Array,
  node: number,
  parent: PathEntry[],
  zero: number,
  one: number,
  feature: number,
): void {
  let path = extend(parent, zero, one, feature);
  const split = at(tree.f, node);
  if (split < 0) {
    const value = at(tree.v, node);
    for (let i = 1; i < path.length; i += 1) {
      const entry = at(path, i);
      output[entry.feature] = at(output, entry.feature) + unwoundSum(path, i) * (entry.one - entry.zero) * value;
    }
    return;
  }
  const left = at(tree.l, node);
  const right = at(tree.r, node);
  const [hot, cold] = goesLeft(tree, node, row) ? [left, right] : [right, left];
  const seen = path.findIndex((entry, index) => index > 0 && entry.feature === split);
  let incomingZero = 1;
  let incomingOne = 1;
  if (seen > 0) {
    incomingZero = at(path, seen).zero;
    incomingOne = at(path, seen).one;
    path = unwind(path, seen);
  }
  const cover = at(tree.c, node);
  descend(tree, row, output, hot, path, (incomingZero * at(tree.c, hot)) / cover, incomingOne, split);
  descend(tree, row, output, cold, path, (incomingZero * at(tree.c, cold)) / cover, 0, split);
}

export function treeShap(trees: readonly Tree[], row: Float32Array): Float64Array {
  const output = new Float64Array(row.length);
  for (const tree of trees) {
    if (at(tree.f, 0) >= 0) descend(tree, row, output, 0, [], 1, 1, -1);
  }
  return output;
}
