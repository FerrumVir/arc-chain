import assert from "node:assert/strict";
import { cp, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { gunzipSync } from "node:zlib";
import { explanationSchema, type Tree } from "../src/contract.mjs";
import { ARTIFACTS, loadFixtures, matchesReference } from "../src/fixtures.mjs";
import { AntiRugScorer, featureRow, phaseOf } from "../src/scorer.mjs";
import { goesLeft, treeShap } from "../src/treeshap.mjs";

const fixtures = await loadFixtures();
const scorer = await AntiRugScorer.load(ARTIFACTS);

type Heads = ReturnType<typeof explanationSchema.parse>["heads"];

async function heads(phase: string): Promise<Heads> {
  const packed = await readFile(join(ARTIFACTS, `${phase}.explain.json.gz`));
  return explanationSchema.parse(JSON.parse(gunzipSync(packed).toString("utf8"))).heads;
}

test("every output matches the Python reference on every fixture", async () => {
  for (const { snapshot, features, expected, leading_hazard: leading } of fixtures) {
    const score = await scorer.score({ snapshot, features });
    assert.ok(matchesReference(score, expected), snapshot);
    assert.equal(score.reasonsFor, leading);
    assert.equal(score.reasons.length, 5);
  }
});

test("survival never rises with a longer horizon", async () => {
  for (const { snapshot, features } of fixtures) {
    const { survival } = await scorer.score({ snapshot, features });
    const curve = [1, survival["15m"], survival["1h"], survival["4h"], survival["24h"], 0];
    curve.slice(1).forEach((value, index) => assert.ok(value <= (curve[index] ?? Number.NaN)));
  }
});

test("TreeSHAP equals the LightGBM contributions", async () => {
  const trees = { pregrad: await heads("pregrad"), postgrad: await heads("postgrad") };
  for (const { snapshot, features, leading_hazard: leading, contributions } of fixtures) {
    const actual = treeShap(trees[phaseOf(snapshot)][leading], featureRow(scorer.featureNames, features));
    contributions.forEach((value, index) => {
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
    scorer.score({ snapshot: fixture.snapshot, features: { ...fixture.features, is_mayhem_mode: Number.POSITIVE_INFINITY } }),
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
