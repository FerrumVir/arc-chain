import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { gunzipSync } from "node:zlib";
import { InferenceSession, Tensor } from "onnxruntime-node";
import {
  explanationSchema,
  manifestSchema,
  requestSchema,
  type Manifest,
  type Phase,
  type ScoreRequest,
  type Snapshot,
  type Tree,
} from "./contract.mjs";
import { treeShap } from "./treeshap.mjs";

export interface Reason {
  feature: string;
  value: number | null;
  contribution: number;
}

export type Verdict = "reject" | "insider_controlled" | "not_rejected";

export interface Score {
  modelVersion: string;
  phase: Phase;
  snapshot: Snapshot;
  verdict: Verdict;
  rugProbability: number;
  surviveProbability: number | null;
  organicSurvivalProbability: number | null;
  reasons: Reason[];
}

interface PhaseModel {
  session: InferenceSession;
  rugTrees: readonly Tree[];
}

const REASON_COUNT = 5;

export function phaseOf(snapshot: Snapshot): Phase {
  return snapshot.startsWith("grad") ? "postgrad" : "pregrad";
}

async function verifiedArtifact(folder: string, name: string, manifest: Manifest): Promise<Buffer> {
  const expected = manifest.artifacts[name];
  if (!expected) throw new Error(`the manifest does not list ${name}`);
  const content = await readFile(join(folder, name));
  if (createHash("sha256").update(content).digest("hex") !== expected.sha256) {
    throw new Error(`${name} does not match its manifest digest`);
  }
  return content;
}

async function loadPhase(folder: string, phase: Phase, manifest: Manifest): Promise<PhaseModel> {
  const model = await verifiedArtifact(folder, `${phase}.onnx`, manifest);
  const packed = await verifiedArtifact(folder, `${phase}.explain.json.gz`, manifest);
  const explanation = explanationSchema.parse(JSON.parse(gunzipSync(packed).toString("utf8")));
  if (explanation.features.join() !== manifest.features.join()) {
    throw new Error(`${phase} explanation uses a different feature order`);
  }
  const rugTrees = explanation.heads["rug"];
  if (!rugTrees) throw new Error(`${phase} explanation has no rug head`);
  const session = await InferenceSession.create(model, {
    executionProviders: ["cpu"],
    intraOpNumThreads: 1,
    interOpNumThreads: 1,
    graphOptimizationLevel: "all",
  });
  return { session, rugTrees };
}

export function featureRow(names: readonly string[], features: ScoreRequest["features"]): Float32Array {
  const unknown = Object.keys(features).filter((name) => !names.includes(name));
  const absent = names.filter((name) => !(name in features));
  if (unknown.length > 0) throw new Error(`unknown features: ${unknown.join(", ")}`);
  if (absent.length > 0) throw new Error(`missing features: ${absent.join(", ")}`);
  return Float32Array.from(names, (name) => features[name] ?? Number.NaN);
}

function isLive(rule: Manifest["live_rule"], phase: Phase, features: ScoreRequest["features"]): boolean {
  const liquidity = features["liquidity_usd"] ?? 0;
  if (phase === "postgrad") return liquidity >= rule.min_pool_liquidity_usd;
  return liquidity >= rule.min_curve_liquidity_usd && (features["distinct_buyers"] ?? 0) >= rule.min_curve_buyers;
}

function output(values: InferenceSession.OnnxValueMapType, name: string): number {
  const data = values[name]?.data;
  if (!(data instanceof Float32Array) || data[0] === undefined) throw new Error(`the model returned no ${name}`);
  return data[0];
}

function strongestReasons(names: readonly string[], row: Float32Array, trees: readonly Tree[]): Reason[] {
  const contributions = treeShap(trees, row);
  return names
    .map((feature, index) => {
      const value = row[index] ?? Number.NaN;
      return { feature, value: Number.isNaN(value) ? null : value, contribution: contributions[index] ?? 0 };
    })
    .sort((a, b) => Math.abs(b.contribution) - Math.abs(a.contribution) || a.feature.localeCompare(b.feature))
    .slice(0, REASON_COUNT);
}

export class AntiRugScorer {
  private constructor(
    private readonly manifest: Manifest,
    private readonly models: Record<Phase, PhaseModel>,
  ) {}

  static async load(folder: string): Promise<AntiRugScorer> {
    const manifest = manifestSchema.parse(JSON.parse(await readFile(join(folder, "manifest.json"), "utf8")));
    const [pregrad, postgrad] = await Promise.all([
      loadPhase(folder, "pregrad", manifest),
      loadPhase(folder, "postgrad", manifest),
    ]);
    return new AntiRugScorer(manifest, { pregrad, postgrad });
  }

  get featureNames(): readonly string[] {
    return this.manifest.features;
  }

  async score(input: unknown): Promise<Score> {
    const { snapshot, features } = requestSchema.parse(input);
    const phase = phaseOf(snapshot);
    const limits = this.manifest.thresholds[phase][snapshot];
    if (!limits) throw new Error(`no thresholds for ${snapshot}`);
    const row = featureRow(this.manifest.features, features);
    const { session, rugTrees } = this.models[phase];
    const values = await session.run({ features: new Tensor("float32", row, [1, row.length]) });
    const gate = this.manifest.insider_gate;
    const controlled =
      phase === "postgrad" &&
      (features["top10_share"] ?? 0) >= gate.top10_share &&
      (features["buy_sol_ratio"] ?? 0) >= gate.buy_sol_ratio;
    const cut = isLive(this.manifest.live_rule, phase, features) ? limits.live_reject_margin : limits.reject_margin;
    const rejected = output(values, "rug_margin") >= cut;
    return {
      modelVersion: this.manifest.version,
      phase,
      snapshot,
      verdict: controlled ? "insider_controlled" : rejected ? "reject" : "not_rejected",
      rugProbability: output(values, "rug_probability"),
      surviveProbability: phase === "postgrad" ? output(values, "survive_probability") : null,
      organicSurvivalProbability: phase === "postgrad" ? output(values, "organic_probability") : null,
      reasons: strongestReasons(this.manifest.features, row, rugTrees),
    };
  }
}
