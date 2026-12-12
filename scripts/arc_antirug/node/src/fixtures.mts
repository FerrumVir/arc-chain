import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { z } from "zod";
import { SNAPSHOTS } from "./contract.mjs";

const root = new URL("../../../", import.meta.url);

export const ARTIFACTS = fileURLToPath(new URL("artifacts", root));

const fixtureSchema = z.array(
  z.object({
    snapshot: z.enum(SNAPSHOTS),
    features: z.record(z.string(), z.number().nullable()),
    expected: z.object({
      rug_probability: z.number(),
      survive_probability: z.number().optional(),
      organic_probability: z.number().optional(),
    }),
    rug_contributions: z.array(z.number()).length(65),
  }),
);

export type Fixture = z.infer<typeof fixtureSchema>[number];

export async function loadFixtures(): Promise<Fixture[]> {
  const text = await readFile(new URL("node/test/fixtures.json", root), "utf8");
  return fixtureSchema.parse(JSON.parse(text));
}
