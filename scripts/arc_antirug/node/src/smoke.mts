import { performance } from "node:perf_hooks";
import { ARTIFACTS, loadFixtures, type Fixture } from "./fixtures.mjs";
import { AntiRugScorer, type Score } from "./scorer.mjs";

const ROUNDS = 5_000;
const P99_LIMIT_MS = 50;
const TOLERANCE = 1e-6;

function quantile(sorted: readonly number[], share: number): number {
  return sorted[Math.min(sorted.length - 1, Math.floor(share * sorted.length))] ?? Number.NaN;
}

function matches(actual: Score, expected: Fixture["expected"]): boolean {
  const pairs: ReadonlyArray<readonly [number | null, number | undefined]> = [
    [actual.rugProbability, expected.rug_probability],
    [actual.surviveProbability, expected.survive_probability],
    [actual.organicSurvivalProbability, expected.organic_probability],
  ];
  return pairs.every(([left, right]) => Math.abs((left ?? 0) - (right ?? 0)) <= TOLERANCE);
}

const fixtures = await loadFixtures();
const loadStarted = performance.now();
const scorer = await AntiRugScorer.load(ARTIFACTS);
const loadMs = performance.now() - loadStarted;

const reference = new Map<Fixture, string>();
const times: number[] = [];
let mismatches = 0;
let drift = 0;
for (let round = 0; round < ROUNDS; round += 1) {
  const fixture = fixtures[round % fixtures.length];
  if (!fixture) throw new Error("no fixtures");
  const started = performance.now();
  const score = await scorer.score({ snapshot: fixture.snapshot, features: fixture.features });
  times.push(performance.now() - started);
  if (!matches(score, fixture.expected)) mismatches += 1;
  const text = JSON.stringify(score);
  const first = reference.get(fixture);
  if (first === undefined) reference.set(fixture, text);
  else if (first !== text) drift += 1;
}
times.sort((a, b) => a - b);
const report = {
  node: process.version,
  platform: `${process.platform}-${process.arch}`,
  calls: ROUNDS,
  fixtures: fixtures.length,
  loadMs: Number(loadMs.toFixed(1)),
  p50Ms: Number(quantile(times, 0.5).toFixed(3)),
  p99Ms: Number(quantile(times, 0.99).toFixed(3)),
  maxMs: Number(quantile(times, 1).toFixed(3)),
  mismatches,
  drift,
  passed: mismatches === 0 && drift === 0 && quantile(times, 0.99) < P99_LIMIT_MS,
};
console.log(JSON.stringify(report, null, 2));
if (!report.passed) process.exitCode = 1;
