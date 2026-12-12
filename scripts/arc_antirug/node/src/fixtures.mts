import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { z } from "zod";
import { SNAPSHOTS, VERDICT_HAZARDS } from "./contract.mjs";
import type { Score } from "./scorer.mjs";

const TOLERANCE = 1e-6;
const root = new URL("../../../", import.meta.url);

export const ARTIFACTS = fileURLToPath(new URL("artifacts", root));

const fixtureSchema = z.array(
  z.object({
    snapshot: z.enum(SNAPSHOTS),
    features: z.record(z.string(), z.number().nullable()),
    expected: z.object({
      h_15m: z.number(),
      h_1h_cond: z.number(),
      h_4h_cond: z.number(),
      h_24h_cond: z.number(),
      survive_15m: z.number(),
      survive_1h: z.number(),
      survive_4h: z.number(),
      survive_24h: z.number(),
      q_mdd_4h: z.number(),
      y_grad_real_4h: z.number().optional(),
    }),
    leading_hazard: z.enum(VERDICT_HAZARDS),
    contributions: z.array(z.number()).length(65),
  }),
);

export type Fixture = z.infer<typeof fixtureSchema>[number];

export async function loadFixtures(): Promise<Fixture[]> {
  const text = await readFile(new URL("node/test/fixtures.json", root), "utf8");
  return fixtureSchema.parse(JSON.parse(text));
}

export function matchesReference(actual: Score, expected: Fixture["expected"]): boolean {
  const pairs: ReadonlyArray<readonly [number | null, number | undefined]> = [
    [actual.hazard["15m"], expected.h_15m],
    [actual.hazard["1h"], expected.h_1h_cond],
    [actual.hazard["4h"], expected.h_4h_cond],
    [actual.hazard["24h"], expected.h_24h_cond],
    [actual.survival["15m"], expected.survive_15m],
    [actual.survival["1h"], expected.survive_1h],
    [actual.survival["4h"], expected.survive_4h],
    [actual.survival["24h"], expected.survive_24h],
    [actual.drawdownBound4h, expected.q_mdd_4h],
    [actual.graduationProbability4h, expected.y_grad_real_4h],
  ];
  return pairs.every(([left, right]) =>
    left === null || right === undefined ? left === null && right === undefined : Math.abs(left - right) <= TOLERANCE,
  );
}
