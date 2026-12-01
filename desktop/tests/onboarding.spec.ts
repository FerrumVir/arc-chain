import { expect, test, type Page } from "@playwright/test";
import { PLAIN_COPY } from "../src/lib/plain-copy";
import { clearState, seedComputePrompt, walkToLaunch, wheelIntoView } from "./helpers";

async function savedConfig(page: Page) {
  return page.evaluate(() => {
    const raw = localStorage.getItem("arc-desktop-state-v1");
    return raw ? JSON.parse(raw).config : null;
  });
}

test.describe("Onboarding wizard", () => {
  test.beforeEach(async ({ page }) => {
    await clearState(page);
  });

  test("walks through all four steps and lands on Home", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1180, height: 780 });
    await seedComputePrompt(page);
    await page.goto("/");

    await expect(page.getByTestId("onboarding")).toBeVisible();
    await expect(page.getByTestId("step-welcome")).toBeVisible();
    await expect(
      page.getByRole("heading", { name: /welcome to arc/i }),
    ).toBeVisible();
    await wheelIntoView(page, page.getByTestId("btn-continue-welcome"));
    await page.getByTestId("btn-continue-welcome").click();

    await expect(page.getByTestId("step-identity")).toBeVisible();
    await expect(page.getByTestId("identity-address")).toContainText("99".repeat(16));
    await expect(page.getByTestId("btn-continue-identity")).toBeDisabled();
    await page.getByTestId("btn-reveal-seed").click();
    await expect(page.getByTestId("btn-continue-identity")).toBeEnabled();
    await wheelIntoView(page, page.getByTestId("btn-continue-identity"));
    await page.getByTestId("btn-continue-identity").click();

    await expect(page.getByTestId("step-model")).toBeVisible();
    await expect(
      page.getByRole("heading", { name: PLAIN_COPY.setup.compute.title, level: 1 }),
    ).toBeVisible();
    await expect(page.getByTestId("compute-choice-default")).toHaveText(
      PLAIN_COPY.setup.compute.body,
    );
    const computeSwitch = page.getByRole("switch", { name: PLAIN_COPY.setup.compute.control });
    await expect(computeSwitch).toBeChecked();
    await expect(page.getByTestId("tier-standard")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("tier-standard")).toContainText("Recommended");
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "false");
    await expect(page.getByTestId("step-model")).not.toContainText("off until you select");
    const disclosure = page.getByTestId("contribution-disclosure");
    await expect(disclosure).toBeVisible();
    const runs = disclosure.getByTestId("disclosure-runs");
    await expect(runs).toContainText("your node runs AI jobs for the ARC network on this computer");
    await expect(runs).toContainText("it receives a prompt and sends back the generated text");
    const when = disclosure.getByTestId("disclosure-when");
    await expect(when).toContainText("from the menu bar or system tray after you close the window");
    await expect(when).toContainText("after you log in while Start node on app launch is on");
    const power = disclosure.getByTestId("disclosure-power");
    await expect(power).toContainText("up to a quarter of your processor");
    await expect(power).not.toContainText("every processor core");
    await expect(power).toContainText("battery drain");
    const keepAwake = disclosure.getByTestId("disclosure-keep-awake");
    await expect(keepAwake).toContainText("Off unless you turn it on in Settings.");
    await expect(keepAwake).toContainText("does not sleep on its own while a job is computing");
    await expect(keepAwake).toContainText("on Linux a sleep you request is also blocked until the job ends");
    await expect(keepAwake).toContainText("closing the lid can still put it to sleep");
    await expect(page.getByTestId("btn-continue-model")).toBeEnabled();
    await computeSwitch.click();
    await expect(computeSwitch).not.toBeChecked();
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("tier-standard")).toHaveAttribute("aria-pressed", "false");
    await expect(page.getByTestId("btn-continue-model")).toBeEnabled();
    await computeSwitch.click();
    await expect(computeSwitch).toBeChecked();
    await expect(page.getByTestId("tier-standard")).toHaveAttribute("aria-pressed", "true");
    await page.getByTestId("tier-skip").click();
    await expect(computeSwitch).not.toBeChecked();
    await page.getByTestId("tier-standard").click();
    await expect(computeSwitch).toBeChecked();
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "false");
    await wheelIntoView(page, page.getByTestId("btn-continue-model"));
    await page.getByTestId("btn-continue-model").click();

    await expect(page.getByTestId("step-launch")).toBeVisible();
    await expect(page.getByTestId("launch-summary")).toContainText(
      PLAIN_COPY.setup.readyWithModelInBackground("3.80 GB"),
    );
    await expect(page.getByTestId("launch-summary")).toContainText("downloads its AI model");
    await expect(page.getByRole("button", { name: /start my node/i })).toBeVisible();
    await expect(page.getByTestId("launch-testnet-note")).toHaveText(
      PLAIN_COPY.setup.testnet,
    );
    await wheelIntoView(page, page.getByTestId("btn-launch"));
    await page.getByTestId("btn-launch").click();

    await expect(page.getByTestId("inference-screen")).toBeVisible({ timeout: 15_000 });
    await expect(
      page.getByRole("heading", { name: PLAIN_COPY.home.title, level: 1 }),
    ).toBeVisible();
    await expect(page.getByTestId("node-strip")).toBeVisible();
    await expect.poll(async () => (await savedConfig(page))?.role).toBe("worker");
    const saved = await savedConfig(page);
    expect(saved?.computeConsent).toBe(true);
    expect(saved?.workerThreads).toBe(6);
    expect(saved?.modelPath).toBe("/mock/.arc/models/standard.gguf");

    await page.getByTestId("nav-settings").click();
    await expect(page.getByTestId("compute-consent-toggle")).toBeChecked();
    await expect(page.getByTestId("compute-share-note")).toHaveText(
      "Uses up to a quarter of your processor at low priority, and about 8 GB of memory while ARC Node is running. It keeps running on battery. Turn this off to stop ARC jobs and free that memory.",
    );
    await expect(page.getByTestId("worker-threads-value")).toHaveText("6 / 24");
    await expect(page.getByTestId("compute-prompt-dialog")).toHaveCount(0);
  });

  test("progress dots update per step (4 dots, one per wizard step)", async ({
    page,
  }) => {
    await page.goto("/");
    await expect(page.getByTestId("step-dot-0")).toHaveClass(/active/);
    await expect(page.getByTestId("step-dot-3")).toBeVisible();
    await expect(page.getByTestId("step-dot-4")).toHaveCount(0);
    await page.getByTestId("btn-continue-welcome").click();
    await expect(page.getByTestId("step-dot-0")).toHaveClass(/done/);
    await expect(page.getByTestId("step-dot-1")).toHaveClass(/active/);
  });

  test("keeps setup visible while the binary download is pending or fails", async ({ page }) => {
    await page.addInitScript(() => {
      const state = window as unknown as {
        __ARC_MOCK__: Record<string, unknown>;
        rejectSetupDownload: () => void;
      };
      state.__ARC_MOCK__ = {
        ensure_binary: new Promise((_resolve, reject) => {
          state.rejectSetupDownload = () => reject(new Error("release checksum manifest returned HTTP 404"));
        }),
      };
    });
    await page.goto("/");
    await page.getByTestId("btn-continue-welcome").click();
    await page.getByTestId("btn-reveal-seed").click();
    await page.getByTestId("btn-continue-identity").click();
    await page.getByTestId("tier-skip").click();
    await page.getByTestId("btn-continue-model").click();
    await page.getByTestId("btn-launch").click();
    await expect(page.getByTestId("step-launch")).toBeVisible();
    await expect(page.getByTestId("dashboard")).toHaveCount(0);
    await page.evaluate(() => {
      (window as unknown as { rejectSetupDownload: () => void }).rejectSetupDownload();
    });
    const failure = page.getByTestId("launch-error");
    await expect(failure.getByTestId("start-failure-title")).toBeVisible();
    await expect(failure.getByTestId("start-failure-details")).toHaveText(
      "release checksum manifest returned HTTP 404",
    );
    await expect(failure.getByTestId("btn-start-failure-restart")).toHaveCount(0);
    await expect(page.getByTestId("btn-continue-to-arc")).toHaveText(
      PLAIN_COPY.actions.continueToArc,
    );
    await expect(page.getByRole("button", { name: /try again/i })).toBeEnabled();
    await failure.getByTestId("btn-start-failure-details").click();
    await expect(failure.getByTestId("start-failure-details")).toBeHidden();
    await expect(page.getByTestId("dashboard")).toHaveCount(0);
  });

  test("a node that will not start lets setup finish on Home, where the strip has the fix", async ({
    page,
  }) => {
    const refusal =
      "ARC refused to start the node because chain-data migration is not safely resolved: managed-node durability recovery failed: ARC refused to start the node because chain-data migration is not safely resolved: managed-node startup reconciliation is still in progress; binary replacement and node start are temporarily blocked. Restart ARC after repairing the reported path or permissions; do not point v0.8 at the preserved legacy directory.. Restart ARC after repairing the reported path or permissions; do not point v0.8 at the preserved legacy directory.";
    await page.addInitScript((message) => {
      (window as unknown as { __ARC_MOCK__: Record<string, unknown> }).__ARC_MOCK__ = {
        start_node: {
          then: (_resolve: unknown, reject: (reason: unknown) => void) => reject(message),
        },
        node_start_block: message,
      };
    }, refusal);
    await page.goto("/");
    await walkToLaunch(page);
    await page.getByTestId("btn-launch").click();

    const failure = page.getByTestId("launch-error");
    await expect(failure.getByTestId("start-failure-title")).toHaveText(
      PLAIN_COPY.startFailure.blocked.title,
    );
    await expect(failure.getByTestId("btn-start-failure-restart")).toHaveCount(0);
    await expect(failure.getByTestId("start-failure-details")).toBeHidden();
    await expect(page.getByTestId("launch-continue-hint")).toHaveText(
      PLAIN_COPY.setup.failedHint,
    );

    await failure.getByTestId("btn-start-failure-details").click();
    const details = failure.getByTestId("start-failure-details");
    await expect(details).toBeVisible();
    const text = (await details.textContent()) ?? "";
    expect(text.split("ARC refused to start the node")).toHaveLength(2);
    expect(text.split("Restart ARC after repairing")).toHaveLength(2);
    await expect(failure.getByTestId("btn-start-failure-copy")).toBeVisible();
    for (const [testId, expected] of [
      ["start-failure-title", "text"],
      ["start-failure-details", "text"],
      ["btn-start-failure-copy", "none"],
    ] as const) {
      const value = await failure
        .getByTestId(testId)
        .evaluate((element) => getComputedStyle(element).userSelect);
      expect(value, testId).toBe(expected);
    }
    await expect(page.getByTestId("dashboard")).toHaveCount(0);

    await page.getByTestId("btn-continue-to-arc").click();
    await expect(page.getByTestId("inference-screen")).toBeVisible();
    const strip = page.getByTestId("node-strip");
    await expect(strip.getByTestId("node-strip-sentence")).toHaveText(
      PLAIN_COPY.startFailure.blocked.title,
    );
    await expect(strip.getByTestId("node-strip-action")).toHaveText(
      PLAIN_COPY.actions.restartArc,
    );
    await expect(page.getByTestId("inference-prompt")).toBeEnabled();
  });

  test("back button returns to prior step", async ({ page }) => {
    await page.goto("/");
    await page.getByTestId("btn-continue-welcome").click();
    await expect(page.getByTestId("step-identity")).toBeVisible();
    await page.getByRole("button", { name: "Back" }).click();
    await expect(page.getByTestId("step-welcome")).toBeVisible();
  });

  test("seed phrase is blurred until revealed", async ({ page }) => {
    await page.goto("/");
    await page.getByTestId("btn-continue-welcome").click();
    await expect(page.getByTestId("btn-reveal-seed")).toBeVisible();
    await page.getByTestId("btn-reveal-seed").click();
    await expect(page.getByTestId("btn-reveal-seed")).toHaveCount(0);
  });

  test("no role or hardware step exists anymore", async ({ page }) => {
    await page.goto("/");
    await page.getByTestId("btn-continue-welcome").click();
    await expect(page.getByTestId("step-hardware")).toHaveCount(0);
    await expect(page.getByTestId("step-role")).toHaveCount(0);
  });

  test("does not promise model size, setup, or automatic updates will earn rewards", async ({
    page,
  }) => {
    await page.goto("/");
    await expect(page.getByText(PLAIN_COPY.home.shareBody)).toBeVisible();
    await expect(page.getByText(/you start earning/i)).toHaveCount(0);
    await page.getByTestId("btn-continue-welcome").click();
    await page.getByTestId("btn-reveal-seed").click();
    await page.getByTestId("btn-continue-identity").click();
    await expect(page.getByTestId("step-model")).toContainText(
      /exact artifact ID/i,
    );
    await expect(page.getByTestId("step-model")).toContainText(
      /do not multiply rewards or guarantee demand/i,
    );
    const compute = PLAIN_COPY.setup.compute;
    for (const copy of [
      compute.title,
      compute.body,
      compute.control,
      compute.belowMemoryFloor,
      PLAIN_COPY.setup.readyWithModelInBackground("3.80 GB"),
      PLAIN_COPY.settings.computeShare(6, 24),
    ]) {
      expect(copy).not.toMatch(/earn|\$ARC|reward|paid|payment/i);
    }
    await expect(page.getByTestId("compute-choice-default")).not.toContainText(/earn|reward/i);
  });

  test("a .deb or .rpm install isn't promised automatic updates", async ({ page }) => {
    await page.addInitScript(() => {
      (window as unknown as { __ARC_MOCK__: Record<string, unknown> }).__ARC_MOCK__ = {
        update_install_policy: {
          canInstall: false,
          channel: "package-manager",
          instructions:
            "A signed update is available. Install the new .deb or .rpm with the same package manager used for this ARC installation.",
        },
      };
    });
    await page.goto("/");
    await expect(page.getByText(PLAIN_COPY.home.shareBody)).toBeVisible();
    await expect(page.getByText(/updates automatically/i)).toHaveCount(0);
  });

  test("observer setup never claims that a model will be downloaded", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 960, height: 640 });
    await page.goto("/");
    await wheelIntoView(page, page.getByTestId("btn-continue-welcome"));
    await page.getByTestId("btn-continue-welcome").click();
    await page.getByTestId("btn-reveal-seed").click();
    await wheelIntoView(page, page.getByTestId("btn-continue-identity"));
    await page.getByTestId("btn-continue-identity").click();
    await expect(page.getByTestId("tier-standard")).toContainText("Recommended");
    const computeSwitch = page.getByRole("switch", { name: PLAIN_COPY.setup.compute.control });
    await expect(computeSwitch).toBeChecked();
    await wheelIntoView(page, page.getByTestId("tier-skip"));
    await page.getByTestId("tier-skip").click();
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("tier-standard")).toHaveAttribute("aria-pressed", "false");
    await expect(computeSwitch).not.toBeChecked();
    await wheelIntoView(page, page.getByTestId("btn-continue-model"));
    await page.getByTestId("btn-continue-model").click();

    const summary = page.getByTestId("launch-summary");
    await expect(summary).toContainText(PLAIN_COPY.setup.readyWithoutModel);
    await expect(summary).toContainText("doesn't run AI jobs");
    await expect(summary).not.toContainText("downloads its AI model");

    await wheelIntoView(page, page.getByTestId("btn-launch"));
    await page.getByTestId("btn-launch").click();
    await expect(page.getByTestId("inference-screen")).toBeVisible({ timeout: 15_000 });
    const saved = await savedConfig(page);
    expect(saved?.computeConsent).toBe(false);
    expect(saved?.role).toBe("observer");
    expect(saved?.modelPath).toBeNull();
    expect(saved?.workerThreads).toBeNull();
  });

  test("below-memory-floor setup disables compute, skips downloads, and persists unresolved consent", async ({
    page,
  }, testInfo) => {
    await page.setViewportSize({ width: 960, height: 640 });
    await page.addInitScript(() => {
      const forbiddenCalls: string[] = [];
      const mock: Record<string, unknown> = {
        recommended_tier: "none",
        detect_hardware: {
          platform: "macOS",
          arch: "arm64",
          cpuModel: "Apple M1",
          cpuCores: 8,
          ramGb: 8,
          gpuName: "Apple M1",
          gpuVramGb: 8,
          recommendedModel: "none",
          recommendedRole: "observer",
        },
      };
      for (const cmd of [
        "download_model",
        "existing_model_for_tier",
        "promote_consented_install",
      ]) {
        Object.defineProperty(mock, cmd, {
          enumerable: false,
          configurable: true,
          get() {
            forbiddenCalls.push(cmd);
            return {
              __reject: `below-memory-floor setup must not invoke ${cmd}`,
            };
          },
        });
      }
      const win = window as unknown as {
        __ARC_MOCK__: Record<string, unknown>;
        __ARC_FORBIDDEN_CALLS__: string[];
      };
      win.__ARC_MOCK__ = mock;
      win.__ARC_FORBIDDEN_CALLS__ = forbiddenCalls;
    });
    await page.goto("/");
    await wheelIntoView(page, page.getByTestId("btn-continue-welcome"));
    await page.getByTestId("btn-continue-welcome").click();
    await page.getByTestId("btn-reveal-seed").click();
    await wheelIntoView(page, page.getByTestId("btn-continue-identity"));
    await page.getByTestId("btn-continue-identity").click();

    await expect(page.getByTestId("compute-choice-default")).toHaveText(
      PLAIN_COPY.setup.compute.belowMemoryFloor,
    );
    const computeSwitch = page.getByRole("switch", {
      name: PLAIN_COPY.setup.compute.control,
    });
    await expect(computeSwitch).toBeDisabled();
    await expect(computeSwitch).not.toBeChecked();
    await expect(page.getByTestId("tier-standard")).toBeDisabled();
    await expect(page.getByTestId("tier-standard")).toHaveAttribute("aria-pressed", "false");
    await expect(page.getByTestId("tier-standard")).not.toContainText("Recommended");
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "true");

    await computeSwitch.scrollIntoViewIfNeeded();
    await expect(computeSwitch).toBeInViewport({ ratio: 1 });
    const screenshotPath = testInfo.outputPath("below-memory-floor-compute.png");
    await page.screenshot({ path: screenshotPath });
    await testInfo.attach("below-memory-floor-compute", {
      path: screenshotPath,
      contentType: "image/png",
    });

    await wheelIntoView(page, page.getByTestId("btn-continue-model"));
    await page.getByTestId("btn-continue-model").click();

    const summary = page.getByTestId("launch-summary");
    await expect(summary).toContainText(PLAIN_COPY.setup.readyWithoutModel);
    await expect(summary).not.toContainText("downloads its AI model");

    await wheelIntoView(page, page.getByTestId("btn-launch"));
    await page.getByTestId("btn-launch").click();
    await expect(page.getByTestId("inference-screen")).toBeVisible({ timeout: 15_000 });
    const saved = await savedConfig(page);
    expect(saved?.computeConsent).toBeNull();
    expect(saved?.role).toBe("observer");
    expect(saved?.modelPath).toBeNull();
    expect(saved?.workerThreads).toBeNull();

    await page.getByTestId("nav-settings").click();
    const settingsToggle = page.getByTestId("compute-consent-toggle");
    await expect(settingsToggle).toBeDisabled();
    await expect(settingsToggle).not.toBeChecked();
    const forbiddenCalls = await page.evaluate(
      () =>
        (window as unknown as { __ARC_FORBIDDEN_CALLS__?: string[] })
          .__ARC_FORBIDDEN_CALLS__ ?? [],
    );
    expect(forbiddenCalls).toEqual([]);
  });

  test("waits for memory recommendation before allowing observer skip on below-memory-floor hardware", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 960, height: 640 });
    await page.addInitScript(() => {
      const forbiddenCalls: string[] = [];
      let resolveTier: ((tier: string) => void) | null = null;
      const tierPromise = new Promise<string>((resolve) => {
        resolveTier = resolve;
      });
      const mock: Record<string, unknown> = {
        recommended_tier: tierPromise,
        detect_hardware: {
          platform: "macOS",
          arch: "arm64",
          cpuModel: "Apple M1",
          cpuCores: 8,
          ramGb: 8,
          gpuName: "Apple M1",
          gpuVramGb: 8,
          recommendedModel: "none",
          recommendedRole: "observer",
        },
      };
      for (const cmd of [
        "download_model",
        "existing_model_for_tier",
        "promote_consented_install",
      ]) {
        Object.defineProperty(mock, cmd, {
          enumerable: false,
          configurable: true,
          get() {
            forbiddenCalls.push(cmd);
            return {
              __reject: `below-memory-floor setup must not invoke ${cmd}`,
            };
          },
        });
      }
      const win = window as unknown as {
        __ARC_MOCK__: Record<string, unknown>;
        __ARC_FORBIDDEN_CALLS__: string[];
        __ARC_RESOLVE_RECOMMENDED_TIER__: (tier: string) => void;
      };
      win.__ARC_MOCK__ = mock;
      win.__ARC_FORBIDDEN_CALLS__ = forbiddenCalls;
      win.__ARC_RESOLVE_RECOMMENDED_TIER__ = (tier: string) => {
        resolveTier?.(tier);
      };
    });
    await page.goto("/");
    await wheelIntoView(page, page.getByTestId("btn-continue-welcome"));
    await page.getByTestId("btn-continue-welcome").click();
    await page.getByTestId("btn-reveal-seed").click();
    await wheelIntoView(page, page.getByTestId("btn-continue-identity"));
    await page.getByTestId("btn-continue-identity").click();

    await expect(page.getByTestId("step-model")).toBeVisible();
    await expect(page.getByTestId("compute-switch")).toBeDisabled();
    await expect(page.getByTestId("tier-skip")).toBeDisabled();
    await expect(page.getByTestId("btn-continue-model")).toBeDisabled();

    await page.evaluate(() => {
      (
        window as unknown as {
          __ARC_RESOLVE_RECOMMENDED_TIER__: (tier: string) => void;
        }
      ).__ARC_RESOLVE_RECOMMENDED_TIER__("none");
    });

    await expect(page.getByTestId("compute-choice-default")).toHaveText(
      PLAIN_COPY.setup.compute.belowMemoryFloor,
    );
    await expect(page.getByTestId("compute-switch")).toBeDisabled();
    await expect(page.getByTestId("tier-standard")).toBeDisabled();
    await expect(page.getByTestId("tier-skip")).toBeEnabled();
    await expect(page.getByTestId("tier-skip")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("btn-continue-model")).toBeEnabled();

    await wheelIntoView(page, page.getByTestId("btn-continue-model"));
    await page.getByTestId("btn-continue-model").click();
    await wheelIntoView(page, page.getByTestId("btn-launch"));
    await page.getByTestId("btn-launch").click();
    await expect(page.getByTestId("inference-screen")).toBeVisible({ timeout: 15_000 });

    const saved = await savedConfig(page);
    expect(saved?.computeConsent).toBeNull();
    expect(saved?.role).toBe("observer");
    expect(saved?.modelPath).toBeNull();
    expect(saved?.workerThreads).toBeNull();
    const forbiddenCalls = await page.evaluate(
      () =>
        (window as unknown as { __ARC_FORBIDDEN_CALLS__?: string[] })
          .__ARC_FORBIDDEN_CALLS__ ?? [],
    );
    expect(forbiddenCalls).toEqual([]);
  });
});
