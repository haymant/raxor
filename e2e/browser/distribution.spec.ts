import { test, expect } from "@playwright/test";
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
let skillsA = ""; let skillsB = "";

function fixtureRepo(base: string, name: string, body: string): string {
  const dir = join(base, name);
  mkdirSync(join(dir, "skills/review"), { recursive: true });
  writeFileSync(join(dir, "skills/review/SKILL.md"),
    `---\nname: review\ndescription: review skill\n---\n${body}\n`);
  const git = (args: string[]) => execFileSync("git", args, {
    cwd: dir,
    env: { ...process.env, GIT_AUTHOR_NAME: "test",
      GIT_AUTHOR_EMAIL: "test@localhost", GIT_COMMITTER_NAME: "test",
      GIT_COMMITTER_EMAIL: "test@localhost" } });
  git(["init", "-b", "main"]); git(["add", "-A"]); git(["commit", "-m", "v1"]);
  return dir;
}

test.beforeAll(async () => {
  const base = mkdtempSync(join(tmpdir(), "raxor-dist-e2e-"));
  skillsA = fixtureRepo(base, "skills-a", "review v1");
  skillsB = fixtureRepo(base, "skills-b", "review from B");
  const lake = join(base, "lake");
  proc = spawn(join(root, "target/debug/raxor-server"), [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent") } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});
test.afterAll(() => proc?.kill());

test("distribution import preview/conflict/resolve", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 1000 });
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Distribution setup/ }).click();
  const panel = page.locator('[data-slot="distribution-panel"]');
  await expect(panel).toBeVisible({ timeout: 10000 });

  // Import skills A: preview shows New, apply+confirm activates.
  await page.getByLabel("Distribution git URL").fill(skillsA);
  await page.locator('[data-slot="distribution-preview"]').click();
  await expect(page.locator(
    '[data-slot="distribution-plan-new-skill-review"]'))
    .toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="distribution-apply-confirm"]').click();
  await expect(page.locator(
    '[data-slot="distribution-entry-skill-review-active"]'))
    .toBeVisible({ timeout: 15000 });

  // Import conflicting skills B: preview + apply park conflict,
  // active entry untouched.
  await page.getByLabel("Distribution git URL").fill(skillsB);
  await page.locator('[data-slot="distribution-preview"]').click();
  await expect(page.locator(
    '[data-slot="distribution-plan-conflict-skill-review"]'))
    .toContainText("Conflict", { timeout: 15000 });
  await page.locator('[data-slot="distribution-apply-confirm"]').click();
  await expect(page.locator(
    '[data-slot="distribution-entry-skill-review-conflict"]'))
    .toBeVisible({ timeout: 15000 });
  await expect(page.locator(
    '[data-slot="distribution-entry-skill-review-active"]'))
    .toBeVisible();
  await page.screenshot({ path: join(root,
    "../your_files/raxor-distribution-import-2027-01-01.png") });

  // Resolve by rename -> pending_review under the new name.
  await page.getByLabel("Rename conflicting skill review to")
    .fill("review-b");
  await page.getByRole("button", { name: "Rename conflicting skill review" })
    .click();
  await expect(page.locator(
    '[data-slot="distribution-entry-skill-review-b-pending_review"]'))
    .toBeVisible({ timeout: 15000 });
  await expect(page.locator(
    '[data-slot="distribution-entry-skill-review-conflict"]'))
    .toHaveCount(0);
});
