import { expect, test, type Page } from "@playwright/test";
import { PLAIN_COPY } from "../src/lib/plain-copy";
import { defaultWorkerThreads } from "../src/lib/types";
import { seedComputePrompt, seedMockOverrides, seedOnboarded } from "./helpers";

async function savedConfig(page: Page) {
  return page.evaluate(() => {
    const raw = localStorage.getItem("arc-desktop-state-v1");
    return raw ? JSON.parse(raw).config : null;
  });
}

test.describe("Explicit compute contribution choices", () => {
  test.beforeEach(async ({ page }) => {
    await seedOnboarded(page);
  });

  test("an explicit off stays off until changed, and per-job keep-awake waits for it", async ({
    page,
  }) => {
    for (const [cores, cap] of [
      [1, 1],
      [2, 1],
      [3, 1],
      [4, 1],
      [7, 1],
      [8, 2],
      [12, 3],
      [16, 4],
      [24, 6],
      [64, 16],
    ] as const) {
      expect(defaultWorkerThreads(cores), `${cores} logical cores`).toBe(cap);
    }
    const share = PLAIN_COPY.settings.computeShare;
    const quarter =
      "Uses up to a quarter of your processor at low priority, and about 8 GB of memory while ARC Node is running. It keeps running on battery. Turn this off to stop ARC jobs and free that memory.";
    const rest =
      " at low priority, and about 8 GB of memory while ARC Node is running. It keeps running on battery. Turn this off to stop ARC jobs and free that memory.";
    const whole = `Uses up to your whole processor${rest}`;
    expect(share(6, 24)).toBe(quarter);
    expect(share(3, 12)).toBe(quarter);
    expect(share(1, 16)).toBe(quarter);
    expect(share(7, 24)).toBe(`Uses up to 7 of your 24 processor cores${rest}`);
    expect(share(1, 2)).toBe(`Uses up to 1 of your 2 processor cores${rest}`);
    expect(share(24, 24)).toBe(whole);
    expect(share(null, 24)).toBe(whole);

    await page.goto("/");
    await page.getByTestId("nav-settings").click();
    const consent = page.getByTestId("compute-consent-toggle");
    const keepAwake = page.getByTestId("prevent-sleep-toggle");
    await expect(consent).not.toBeChecked();
    await expect(keepAwake).toBeDisabled();
    await expect(page.getByTestId("compute-share-note")).toHaveCount(0);

    await consent.click();
    await expect(consent).toBeChecked();
    await expect(page.getByTestId("compute-share-note")).toHaveText(whole);
    await expect(keepAwake).toBeEnabled();
    await keepAwake.click();
    await expect(keepAwake).toBeChecked();

    await consent.click();
    await expect(consent).not.toBeChecked();
    await expect(keepAwake).toBeDisabled();
    await expect(page.getByTestId("compute-share-note")).toHaveCount(0);
  });

  test("the dashboard shows jobs completed and verified from the local node", async ({
    page,
  }) => {
    await seedMockOverrides(page, {
      fetch_worker_status: {
        running: true,
        unavailable: null,
        state: "computing",
        publicName: "node-1a2b3c4d",
        coordinatorsRegistered: 5,
        coordinatorsTotal: 6,
        jobsClaimed: 9,
        jobsCompleted: 7,
        jobsVerified: 6,
        jobsFailed: 1,
        jobsDeclined: 1,
        lastJobCompletedUnixMs: Date.now() - 120_000,
        startedUnixMs: Date.now() - 3_600_000,
        preventSleepDuringJobs: false,
      },
    });
    await page.goto("/");
    const card = page.getByTestId("worker-jobs");
    await expect(card.getByTestId("worker-jobs-completed")).toHaveText("7");
    await expect(card.getByTestId("worker-jobs-verified")).toHaveText("6");
    await expect(card.getByTestId("worker-jobs-coordinators")).toHaveText("5 of 6");
    await expect(card.getByTestId("worker-jobs-state")).toHaveText("Computing a job now");
    await expect(card.getByTestId("worker-jobs-detail")).toContainText("node-1a2b3c4d");
  });

  test("the dashboard says contribution is off instead of showing zero jobs", async ({
    page,
  }) => {
    await page.goto("/");
    await expect(page.getByTestId("worker-jobs-off")).toContainText(
      "Compute contribution is off",
    );
    await expect(page.getByTestId("worker-jobs-completed")).toHaveCount(0);
  });
});

test.describe("Upgraded installs activate automatically without a repeat opt-in prompt", () => {
  test("never shows a repeat legacy opt-in dialog and activates before any notice click", async ({
    page,
  }) => {
    await seedOnboarded(page);
    await seedComputePrompt(page);
    await seedMockOverrides(page, {
      load_legacy_compute_question: {
        previousRole: "worker",
        previousModelPath: "~/.arc/models/llama-2-7b-chat.Q4_K_M.gguf",
        detectedBy: "v0.7 chain data was fenced on this launch",
        recordedUnixMs: 1_759_766_400_000,
      },
    });
    await page.goto("/");
    await expect(page.getByTestId("legacy-upgrade-dialog")).toHaveCount(0);
    const notice = page.getByTestId("compute-prompt-dialog");
    await expect(notice).toBeVisible();
    const beforeDismiss = await savedConfig(page);
    expect(beforeDismiss.computeConsent).toBe(true);
    expect(beforeDismiss.workerThreads).toBe(6);
    await notice.getByText("Got it", { exact: true }).click();
    await expect(notice).toBeHidden();
    await page.getByTestId("nav-settings").click();
    await expect(page.getByTestId("compute-consent-toggle")).toBeChecked();
  });

  test("upgraded worker with verified model opens directly without any opt-in prompt and still allows turning off", async ({
    page,
  }) => {
    await seedOnboarded(page);
    await page.addInitScript(() => {
      const data = JSON.parse(localStorage.getItem("arc-desktop-state-v1")!);
      data.config.role = "worker";
      data.config.modelPath = "/Users/ada/.arc/models/llama-2-7b-chat.Q4_K_M.gguf";
      data.config.computeConsent = true;
      data.config.computeDefaultNoticePending = false;
      localStorage.setItem("arc-desktop-state-v1", JSON.stringify(data));
    });
    await page.goto("/");
    await expect(page.getByTestId("app-shell")).toBeVisible();
    await expect(page.getByTestId("legacy-upgrade-dialog")).toHaveCount(0);
    await expect(page.getByTestId("compute-prompt-dialog")).toHaveCount(0);
    await page.getByTestId("nav-settings").click();
    const consent = page.getByTestId("compute-consent-toggle");
    await expect(consent).toBeChecked();
    await consent.click();
    await expect(consent).not.toBeChecked();
    const updated = await savedConfig(page);
    expect(updated.computeConsent).toBe(false);
    expect(updated.role).toBe("observer");
    expect(updated.modelPath).toBeNull();
  });
});

test.describe("Compute copy states this release's facts", () => {
  test("the setup step and every Settings note say priority, memory and battery", () => {
    const { body, belowMemoryFloor } = PLAIN_COPY.setup.compute;
    expect(body).toBe(
      "ARC Node can run AI jobs for the ARC network on this computer. It uses up to a quarter of your processor, at low priority so your own apps come first, and about 8 GB of memory while it is ready for jobs. It keeps running on battery. First it downloads the ARC model, about 4 GB, in the background. You can turn this off here or at any time in Settings.",
    );
    expect(belowMemoryFloor).toBe(
      "This computer has less than 16 GB of memory, so it cannot run the ARC model. Your node starts as an observer without downloading the model, and still relays and verifies.",
    );
    expect(belowMemoryFloor).not.toContain("downloads the model (about 4 GB)");
    expect(belowMemoryFloor).not.toContain("If you turn it on");
    const share = PLAIN_COPY.settings.computeShare;
    for (const note of [share(6, 24), share(7, 24), share(24, 24), share(null, 24)]) {
      expect(note).toContain("at low priority");
      expect(note).toContain("about 8 GB of memory while ARC Node is running");
      expect(note).toContain("It keeps running on battery.");
      expect(note).toContain("Turn this off to stop ARC jobs and free that memory.");
      expect(note).not.toContain("while the app is open");
    }
    expect(body).not.toContain("while the app is open");
    expect(belowMemoryFloor).not.toContain("while the app is open");
    for (const copy of [body, belowMemoryFloor, share(6, 24)]) {
      expect(copy).not.toMatch(/\bidle\b|\bheat\b|\bthrottl|\bpause/i);
    }
  });
});

test.describe("The one-time sharing notice", () => {
  test.beforeEach(async ({ page }) => {
    await seedOnboarded(page);
    await seedComputePrompt(page);
  });

  test("defaults sharing on with the core cap, but keep-awake off; shown once", async ({ page }) => {
    await page.goto("/");
    const dialog = page.getByTestId("compute-prompt-dialog");
    await expect(dialog).toBeVisible();
    await expect(page.locator("#boot")).toHaveCount(0);
    await expect(dialog).toContainText("ARC now shares this computer’s spare compute");
    await expect(dialog.getByTestId("compute-notice-keep-awake")).not.toBeChecked();
    const saved = await savedConfig(page);
    expect(saved.computeConsent).toBe(true);
    expect(saved.workerThreads).toBe(6);
    expect(saved.keepAwakeWhileSharing ?? false).toBe(false);
    await dialog.getByText("Got it", { exact: true }).click();
    await page.reload();
    await expect(page.getByTestId("app-shell")).toBeVisible();
    await page.waitForTimeout(600);
    await expect(dialog).toHaveCount(0);
  });

  test("Turn off stores a refusal and immediately returns to observer", async ({ page }) => {
    await page.goto("/");
    await page.getByTestId("compute-prompt-turn-off").click();
    await expect(page.getByTestId("compute-prompt-dialog")).toBeHidden();
    const saved = await savedConfig(page);
    expect(saved.computeConsent).toBe(false);
    expect(saved.role).toBe("observer");
    expect(saved.modelPath).toBeNull();
    await page.getByTestId("nav-settings").click();
    await expect(page.getByTestId("compute-consent-toggle")).not.toBeChecked();
  });

  test("the opt-in is stored and can be unticked in Settings with one click", async ({ page }) => {
    await page.goto("/");
    const dialog = page.getByTestId("compute-prompt-dialog");
    await dialog.getByTestId("compute-notice-keep-awake").click();
    await expect(dialog.getByTestId("compute-notice-keep-awake")).toBeChecked();
    expect((await savedConfig(page)).keepAwakeWhileSharing).toBe(true);
    expect((await savedConfig(page)).preventSleepDuringJobs ?? false).toBe(false);
    await dialog.getByText("Got it", { exact: true }).click();
    await page.getByTestId("nav-settings").click();
    const toggle = page.getByTestId("sharing-keep-awake-toggle");
    await expect(toggle).toBeChecked();
    await toggle.click();
    await expect(toggle).not.toBeChecked();
    expect((await savedConfig(page)).keepAwakeWhileSharing).toBe(false);
  });

  test("explicit sharing off stays off and gets no notice", async ({ page }) => {
    await page.addInitScript(() => {
      const data = JSON.parse(localStorage.getItem("arc-desktop-state-v1")!);
      data.config.computeConsent = false;
      localStorage.setItem("arc-desktop-state-v1", JSON.stringify(data));
    });
    await page.goto("/");
    await page.getByTestId("nav-settings").click();
    await expect(page.getByTestId("compute-consent-toggle")).not.toBeChecked();
    await expect(page.getByTestId("compute-prompt-dialog")).toHaveCount(0);
  });

  test("hidden launches do not consume the notice; showing acknowledges it", async ({ page }) => {
    const key = "arc-mock-compute-prompt-shown-at";
    await page.addInitScript(() => {
      (window as unknown as { __ARC_MOCK_WINDOW_HIDDEN__: boolean }).__ARC_MOCK_WINDOW_HIDDEN__ = true;
    });
    await page.goto("/");
    await expect(page.getByTestId("app-shell")).toBeAttached();
    await page.waitForTimeout(600);
    await expect(page.getByTestId("compute-prompt-dialog")).toHaveCount(0);
    expect(await page.evaluate((key) => localStorage.getItem(key), key)).toBeNull();
    await page.evaluate(() => {
      (window as unknown as { __ARC_MOCK_WINDOW_HIDDEN__: boolean }).__ARC_MOCK_WINDOW_HIDDEN__ = false;
      window.dispatchEvent(new Event("focus"));
    });
    await expect(page.getByTestId("compute-prompt-dialog")).toBeVisible();
    await expect.poll(() => page.evaluate((key) => localStorage.getItem(key), key)).not.toBeNull();
  });

  test("a failed Turn off stays visible and reports the save error", async ({ page }) => {
    await seedMockOverrides(page, { set_compute_contribution: { __reject: "The settings could not be saved." } });
    await page.goto("/");
    await page.getByTestId("compute-prompt-turn-off").click();
    await expect(page.getByTestId("compute-prompt-error")).toHaveText("The settings could not be saved.");
    await expect(page.getByTestId("compute-prompt-dialog")).toBeVisible();
  });
});

test.describe("Model file unavailable", () => {
  const runningStatus = {
    running: true,
    pid: 42_731,
    health: "live",
    version: "0.8.23",
    peers: 8,
    round: 43_821,
    committed: 43_820,
    height: 43_820,
    uptimeSeconds: 120,
    address: "99".repeat(32),
    rpcPort: 9090,
    lastError: null,
    coordinatorUrl: null,
    chainHost: "http://140.82.16.112:9090",
    chainHeight: 43_830,
    chainRound: 43_831,
    chainBlockAgeSeconds: 4,
    workerThreads: null,
    cpuCores: 24,
  };

  test.beforeEach(async ({ page }) => {
    await seedOnboarded(page);
  });

  test("a missing model says compute is off and leads to the re-download", async ({
    page,
  }) => {
    await seedMockOverrides(page, {
      node_status: { ...runningStatus, modelUnavailable: "notFound" },
    });
    await page.goto("/");
    const banner = page.getByTestId("model-unavailable-banner");
    await expect(banner).toBeVisible();
    await expect(banner).toHaveAttribute("role", "status");
    await expect(banner).toContainText("Model file not found");
    await expect(banner).toContainText("local compute is off");
    await expect(banner).toContainText("re-download the model in Settings");
    await expect(page.getByTestId("crash-banner")).toHaveCount(0);

    await banner.getByTestId("btn-model-unavailable-settings").click();
    await expect(page.getByTestId("settings-screen")).toBeVisible();
    await page.getByTestId("compute-consent-toggle").click();
    await expect(page.getByTestId("compute-consent-toggle")).toBeChecked();
    const unavailable = page.getByTestId("compute-consent-model-unavailable");
    await expect(unavailable).toContainText("model file was not found");
    await unavailable.getByTestId("btn-redownload-model").click();
    await expect(page.getByTestId("compute-consent-error")).toHaveCount(0);
  });

  test("an unreadable model is reported as unreadable, not missing", async ({
    page,
  }) => {
    await seedMockOverrides(page, {
      node_status: { ...runningStatus, modelUnavailable: "unreadable" },
    });
    await page.goto("/");
    const banner = page.getByTestId("model-unavailable-banner");
    await expect(banner).toContainText("Model file can't be read");
    await expect(banner).toContainText("permissions");
    await expect(banner).not.toContainText("not found");
  });

  test("no banner while the configured model is in use", async ({ page }) => {
    await seedMockOverrides(page, {
      node_status: { ...runningStatus, modelUnavailable: null },
    });
    await page.goto("/");
    await expect(page.getByTestId("dashboard")).toBeVisible();
    await expect(page.getByTestId("model-unavailable-banner")).toHaveCount(0);
  });
});
