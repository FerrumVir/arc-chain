import assert from "node:assert/strict";
import { cp, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import { explanationSchema, type Tree } from "../src/contract.mjs";
import { ARTIFACTS, loadFixtures } from "../src/fixtures.mjs";
import { AntiRugScorer, featureRow, phaseOf } from "../src/scorer.mjs";
import { goesLeft, treeShap } from "../src/treeshap.mjs";

const fixtures = await loadFixtures();
const scorer = await AntiRugScorer.load(ARTIFACTS);

async function rugTrees(phase: string): Promise<readonly Tree[]> {
  const packed = await readFile(join(ARTIFACTS, `${phase}.explain.json.gz`));
  return explanationSchema.parse(JSON.parse(gunzipSync(packed).toString("utf8"))).heads["rug"] ?? [];
}

test("probabilities match the Python reference on every fixture", async () => {
  for (const { snapshot, features, expected } of fixtures) {
    const score = await scorer.score({ snapshot, features });
    assert.ok(Math.abs(score.rugProbability - expected.rug_probability) < 1e-6);
    assert.ok(Math.abs((score.surviveProbability ?? 0) - (expected.survive_probability ?? 0)) < 1e-6);
    assert.ok(Math.abs((score.organicSurvivalProbability ?? 0) - (expected.organic_probability ?? 0)) < 1e-6);
    assert.equal(score.reasons.length, 5);
  }
});

test("TreeSHAP equals the LightGBM contributions", async () => {
  const trees = { pregrad: await rugTrees("pregrad"), postgrad: await rugTrees("postgrad") };
  for (const { snapshot, features, rug_contributions: expected } of fixtures) {
    const actual = treeShap(trees[phaseOf(snapshot)], featureRow(scorer.featureNames, features));
    expected.forEach((value, index) => {
      assert.ok(Math.abs((actual[index] ?? Number.NaN) - value) < 1e-4, `${snapshot} feature ${index}`);
    });
  }
});

test("missing values follow the stored direction", () => {
  const tree: Tree = { f: [0, -1, -1], t: [5, 0, 0], l: [1, 0, 0], r: [2, 0, 0], m: [1, 0, 0], v: [0, -2, 4], c: [4, 3, 1] };
  assert.equal(goesLeft(tree, 0, Float32Array.of(Number.NaN)), true);
  assert.equal(goesLeft(tree, 0, Float32Array.of(6)), false);
  const contribution = treeShap([tree], Float32Array.of(6))[0] ?? Number.NaN;
  assert.ok(Math.abs(contribution - (4 - (-2 * 3 + 4) / 4)) < 1e-12);
});

test("an insider-controlled pool is never reported as merely not rejected", async () => {
  const fixture = fixtures.find((row) => row.snapshot === "grad_10m");
  assert.ok(fixture);
  const features = { ...fixture.features, top10_share: 0.99, buy_sol_ratio: 0.97 };
  assert.equal((await scorer.score({ snapshot: "grad_10m", features })).verdict, "insider_controlled");
});

test("malformed requests are refused", async () => {
  const [fixture] = fixtures;
  assert.ok(fixture);
  const { token_2022: _removed, ...partial } = fixture.features;
  await assert.rejects(scorer.score({ snapshot: fixture.snapshot, features: partial }), /missing features: token_2022/);
  await assert.rejects(
    scorer.score({ snapshot: fixture.snapshot, features: { ...fixture.features, extra: 1 } }),
    /unknown features: extra/,
  );
  await assert.rejects(scorer.score({ snapshot: "launch_2m", features: fixture.features }));
  await assert.rejects(
    scorer.score({ snapshot: fixture.snapshot, features: { ...fixture.features, mayhem: Number.POSITIVE_INFINITY } }),
  );
});

test("a tampered artifact is refused", async () => {
  const folder = await mkdtemp(join(tmpdir(), "arc-antirug-"));
  await cp(ARTIFACTS, folder, { recursive: true });
  const model = await readFile(join(folder, "pregrad.onnx"));
  model[model.length - 1] = (model[model.length - 1] ?? 0) ^ 1;
  await writeFile(join(folder, "pregrad.onnx"), model);
  await assert.rejects(AntiRugScorer.load(folder), /does not match its manifest digest/);
});
