import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { gunzipSync } from "node:zlib";
import { InferenceSession, Tensor } from "onnxruntime-node";
import {
  explanationSchema,
  manifestSchema,
  requestSchema,
  VERDICT_HAZARDS,
  type Manifest,
  type Phase,
  type ScoreRequest,
  type Snapshot,
  type Tree,
  type VerdictHazard,
} from "./contract.mjs";
import { treeShap } from "./treeshap.mjs";

export interface Reason {
  feature: string;
  value: number | null;
  contribution: number;
}

export type Verdict = "reject" | "insider_controlled" | "not_rejected";

export interface HorizonRisk {
  "15m": number;
  "1h": number;
  "4h": number;
  "24h": number;
}

export interface Score {
  modelVersion: string;
  phase: Phase;
  snapshot: Snapshot;
  verdict: Verdict;
  hazard: HorizonRisk;
  survival: HorizonRisk;
  drawdownBound4h: number;
  graduationProbability4h: number | null;
  reasonsFor: VerdictHazard;
  reasons: Reason[];
}

interface PhaseModel {
  session: InferenceSession;
  trees: Record<VerdictHazard, readonly Tree[]>;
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
  const session = await InferenceSession.create(model, {
    executionProviders: ["cpu"],
    intraOpNumThreads: 1,
    interOpNumThreads: 1,
    graphOptimizationLevel: "all",
  });
  return { session, trees: explanation.heads };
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

function leadingHazard(values: InferenceSession.OnnxValueMapType): VerdictHazard {
  return VERDICT_HAZARDS.reduce((best, name) => (output(values, name) > output(values, best) ? name : best));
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
    const { session, trees } = this.models[phase];
    const values = await session.run({ features: new Tensor("float32", row, [1, row.length]) });
    const reasonsFor = leadingHazard(values);
    const gate = this.manifest.insider_gate;
    const controlled =
      phase === "postgrad" &&
      (features["top10_share"] ?? 0) >= gate.top10_share &&
      (features["buy_sol_ratio"] ?? 0) >= gate.buy_sol_ratio;
    const live = isLive(this.manifest.live_rule, phase, features);
    const rejected = output(values, "survive_4h") <= (live ? limits.live_reject_survive_4h : limits.reject_survive_4h);
    return {
      modelVersion: this.manifest.version,
      phase,
      snapshot,
      verdict: controlled ? "insider_controlled" : rejected ? "reject" : "not_rejected",
      hazard: {
        "15m": output(values, "h_15m"),
        "1h": output(values, "h_1h_cond"),
        "4h": output(values, "h_4h_cond"),
        "24h": output(values, "h_24h_cond"),
      },
      survival: {
        "15m": output(values, "survive_15m"),
        "1h": output(values, "survive_1h"),
        "4h": output(values, "survive_4h"),
        "24h": output(values, "survive_24h"),
      },
      drawdownBound4h: output(values, "q_mdd_4h"),
      graduationProbability4h: phase === "pregrad" ? output(values, "y_grad_real_4h") : null,
      reasonsFor,
      reasons: strongestReasons(this.manifest.features, row, trees[reasonsFor]),
    };
  }
}
