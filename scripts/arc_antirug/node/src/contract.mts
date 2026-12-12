import { z } from "zod";

export const PHASES = ["pregrad", "postgrad"] as const;
export const SNAPSHOTS = ["launch_30s", "launch_1m", "launch_5m", "launch_15m", "grad_1m", "grad_10m"] as const;
export const VERDICT_HAZARDS = ["h_15m", "h_1h_cond", "h_4h_cond"] as const;

const digest = z.string().regex(/^[0-9a-f]{64}$/);

const thresholds = z.object({
  reject_survive_4h: z.number(),
  live_reject_survive_4h: z.number(),
});

export const manifestSchema = z.object({
  version: z.string(),
  features: z.array(z.string()).length(65),
  artifacts: z.record(z.string(), z.object({ bytes: z.number().int().positive(), sha256: digest })),
  thresholds: z.object({
    pregrad: z.record(z.string(), thresholds),
    postgrad: z.record(z.string(), thresholds),
  }),
  insider_gate: z.object({ top10_share: z.number(), buy_sol_ratio: z.number() }),
  live_rule: z.object({
    min_curve_buyers: z.number(),
    min_curve_liquidity_usd: z.number(),
    min_pool_liquidity_usd: z.number(),
  }),
});

const treeSchema = z.object({
  f: z.array(z.number().int()),
  t: z.array(z.number()),
  l: z.array(z.number().int()),
  r: z.array(z.number().int()),
  m: z.array(z.number().int()),
  v: z.array(z.number()),
  c: z.array(z.number()),
});

export const explanationSchema = z.object({
  features: z.array(z.string()).length(65),
  heads: z.object({
    h_15m: z.array(treeSchema),
    h_1h_cond: z.array(treeSchema),
    h_4h_cond: z.array(treeSchema),
  }),
});

export const requestSchema = z
  .object({
    snapshot: z.enum(SNAPSHOTS),
    features: z.record(z.string(), z.number().finite().nullable()),
  })
  .strict();

export type Manifest = z.infer<typeof manifestSchema>;
export type Tree = z.infer<typeof treeSchema>;
export type ScoreRequest = z.infer<typeof requestSchema>;
export type VerdictHazard = (typeof VERDICT_HAZARDS)[number];
export type Phase = (typeof PHASES)[number];
export type Snapshot = (typeof SNAPSHOTS)[number];
